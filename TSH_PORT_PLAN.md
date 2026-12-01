# tssh → Rust 迁移分析（预备文档）

> 状态：**只做分析，不动 tssh 代码**。执行前提：`trzsz`（本仓 `main`）先完成收尾与环境验收。
> 源码基线：`C:\Users\dev\Documents\code\trzsz-ssh`，`main` @ `398f767 bump version to v0.1.28`。

## 0. 结论先行

1. tssh 不是"另一个终端工具"，它是**完整的 SSH 客户端 + 会话管理层**：28.2k 行 Go，其中真正难的不是 ssh 协议本身，而是 **UDP 加速（tsshd + quic/kcp/smux）** 与 **多路复用会话**，这两块是 tssh 相对 openssh 的差异化价值。
2. 它 **内嵌 trzsz-go**（`github.com/trzsz/trzsz-go v1.2.1-0.2026...`），并在 `tssh/trzsz.go`、`tssh/tools_upload.go` 里 `trzsz.SetAffectedByWindows(false)`。所以 tssh 的用例正是我们 `trz` 目前踩坑的场景 —— **trz 必须先和它跑通**（见 §6）。
3. 迁移顺序建议：**先让 `trz` 与 tssh(Go) 实测互通（当前优先项）** → 再补 trzsz 剩余环境验收 → 最后才开 tssh 的 Rust 化。不要并行开两条战线。

## 1. 事实基线

| 项 | 数值 |
|---|---|
| Go 文件 | 86（`tssh/` 79、`internal/` 6、`cmd/` 1） |
| 代码行 | **28,203**（含测试 6,328） |
| 最大的文件 | `mux_proxy.go` 1126、`config.go` 982、`login.go` 980、`term_unix.go` 818、`comm.go` 712、`dns.go` 709、`prompt.go` 703、`udp.go` 683、`tools_install.go` 671 |
| 二进制 | `tssh`（`cmd/tssh`），外加 debian/goreleaser 打包 |
| Go 版本 | go 1.26 |

主要第三方依赖（决定了 Rust 化的难点）：

```
golang.org/x/crypto/ssh         SSH 协议
charm.land/bubbletea/v2         TUI（交互式主机选择）
charm.land/lipgloss/v2          样式/布局
github.com/trzsz/trzsz-go       文件传输（已 Rust 化）
github.com/trzsz/tsshd          UDP 加速的服务端
github.com/trzsz/quic-go        QUIC
github.com/trzsz/kcp-go         KCP
github.com/trzsz/smux           多路复用
github.com/trzsz/ssh_config     ssh_config 解析
github.com/skeema/knownhosts    known_hosts
github.com/jcmturner/gokrb5     Kerberos
github.com/trzsz/pageant        Windows Pageant 集成
github.com/trzsz/iterm2         iTerm2 集成
github.com/trzsz/go-socks5      socks5
github.com/ncruces/zenity       原生对话框
github.com/chzyer/readline      行编辑
```

## 2. 功能地图（按文件分组）

| 能力 | 文件 | 备注 |
|---|---|---|
| 参数/配置 | `args.go` `config.go` `effective_config.go` `env.go` | `go-arg` + `ssh_config`，含 `ExOption` 扩展项 |
| 认证 | `auth_method.go` `keys.go` `agent*.go` `krb5.go` `otp.go` `known_hosts.go` `xauth.go` | 密码/公钥/agent/Kerberos/2FA/host key |
| 连接与登录 | `ssh.go` `login.go` `comm.go` `dns.go` | 含 ProxyJump 链、DNS 解析、banner |
| 终端层 | `term_unix.go` `term_windows.go` `console.go` `ctrl_unix.go` `ctrl_windows.go` | 原始模式、信号、ConPTY/pty |
| 主机选择 UI | `prompt.go` `theme.go` `lang.go` | bubbletea v2，搜索/最近/历史/分组 |
| 端口转发 | `forward.go` `forward_tcp.go` `forward_udp.go` `forward_x11.go` | 本地/远程转发、UDP、X11 |
| UDP 加速 | `udp.go` `mux_proto.go` `mux_master.go` `mux_ctrl.go` `mux_proxy.go` | tsshd + quic/kcp + smux |
| 终端复用集成 | `tmgr.go` `tmgr_iterm2.go` `tmgr_tmux.go` `tmgr_wt.go` `tmuxcc.go` | iTerm2/tmux/Windows Terminal |
| 附件/传递 | `attach.go` `waypipe.go` `notif.go` | 文件传输、waypipe、桌面通知 |
| 自动化 | `expect.go` | expect 脚本交互 |
| 文件传输 | `trzsz.go` `tools_upload.go` | 内嵌 trzsz（**我们要替换成 Rust 实现**） |
| 工具集 | `tools.go` `tools_install.go` `tools_list_hosts.go` `tools_new_host.go` `tools_enc_secret.go` | 安装、列主机、加主机、加密配置 |

## 3. Rust 化难点（按风险排序）

1. **UDP 加速协议族（最高）**：`tsshd` 是独立 Go 项目，`mux_proto.go` 里的帧格式要逐字节移植；`kcp-go` 在 Rust 没有成熟等价物（`kcp-rs` 维护弱），`quic-go`→`quinn` 可用但行为差异需要实测；`smux` 与 `yamux` 协议不同，必须自己实现（帧格式简单，可移植）。
2. **SSH 库选型**：`russh`（纯 Rust、async、支持 session/转发）vs `ssh2`（libssh2 绑定，C 依赖）。tssh 需要 ProxyJump 链、agent 转发、X11、UDP 通道，`russh` 覆盖面最好但 async + tokio 会渗透到整个架构。
3. **TUI 重写**：bubbletea v2 是声明式（Elm 架构）；Rust 侧 `ratatui` 是命令式。交互逻辑（搜索、多选、分组、快捷键）需要重新设计，不能逐行翻译。
4. **认证矩阵**：Kerberos（gokrb5）在 Rust 只有 `libgssapi`/`krb5-sys` 之类的绑定，跨平台构建成本高；Windows Pageant、macOS Keychain 需要平台代码。
5. **expect 引擎**：`expect.go` 624 行，是基于 readline 的伪终端交互脚本，需要在 Rust 里重建（`portable-pty` + 自己的匹配器）。
6. **终端集成**：iTerm2/tmux/Windows Terminal 的控制序列、`tmuxcc.go`，与我们已在 trzsz 里做的 tmux CC 支持有重叠 —— **可以复用 trzsz-rust 的 `tmuxcc.rs`**。

## 4. 依赖映射（草案）

| Go | Rust 候选 | 风险 |
|---|---|---|
| `golang.org/x/crypto/ssh` | `russh`（首选）/ `ssh2` | 中 |
| `bubbletea/v2` + `lipgloss/v2` | `ratatui` + `crossterm` | 中（模型要重写） |
| `trzsz-go` | **本仓 trzsz（已有 filter/pty/tmuxcc/tracelog）** | 低 |
| `tsshd` + `quic-go` | `quinn` | 高（协议要照抄） |
| `kcp-go` | 自研或移植 | 高 |
| `smux` | 自研（帧格式 ≠ yamux） | 中高 |
| `ssh_config` | `ssh2-config` 或自研 | 低中 |
| `skeema/knownhosts` | 自研（含 `@cert-authority`） | 中 |
| `gokrb5` | `libgssapi` 绑定 / 调 `kinit` | 高 |
| `pageant` / `iterm2` | `windows-sys` / OSC 序列 | 中 |
| `zenity` / `promptui` / `readline` | `rfd` / 本仓 `chooser.rs` / `rustyline` | 低 |
| `go-arg` | `clap`（已在用） | 低 |

## 5. 与 trzsz-rust 的耦合点（这是**必须先稳定**的部分）

tssh 只用 trzsz 的两处 API：

```go
// tssh/trzsz.go + tssh/tools_upload.go
trzsz.SetAffectedByWindows(false)
filter := trzsz.NewTrzszFilter(clientIn, clientOut, serverIn, serverOut, trzsz.TrzszOptions{...})
filter.SetTunnelConnector(func(port int) net.Conn { ... })
filter.SetProgressColorPair(...)
filter.SetDefaultUploadPath/SetDefaultDownloadPath/SetAllowedAutoUploadDirs
filter.OneTimeUpload(files)      // tssh -U
filter.SetTerminalColumns(...)   // resize
filter.Close() / ResetTerminal() // 退出
```

对应到 Rust（`src/filter.rs`）现状：

| tssh 调用 | Rust 现状 | 差距 |
|---|---|---|
| `SetAffectedByWindows(false)` | `proto::set_affected_by_windows` + `TRZSZ_AFFECTED_BY_WINDOWS` | 已有 |
| `NewTrzszFilter` | `TrzszFilter::new(client_in, client_out, server_in, server_out, options)` | 已有 |
| `SetTunnelConnector` | `set_tunnel_connector` | 已有，但 **tunnel 链路 hang（见下）** |
| `OneTimeUpload` | `one_time_upload`（返回结果通道 + 10 s 未启动报错） | 已有 |
| 其余 `Set*` | 已有 | — |
| `ResetTerminal` | `reset_terminal` | 已有 |

### 5.1 当前阻塞（本轮已定位并临时规避）

用 tssh 内嵌的 trzsz-go 库（`v1.2.1-0.20261024075151`）做真机对拍：

| 服务端 | 客户端装了 tunnel connector | 结果 |
|---|---|---|
| Go `trz` | 是 | 上传 OK |
| Rust `trz` | 否（`-notunnel`） | 上传 OK |
| Rust `trz` | **是** | **`Receive data timeout`（hang）** |

即：**开启 tunnel 时，tssh 风格的客户端会卡死**；关掉 tunnel 后上传/下载均逐字节一致（200 KB 随机数据双向验证）。

处置：`trz`/`tsz` 目前**默认不广播 tunnel 端口**（`TRZSZ_TUNNEL=1` 才开），客户端因此走普通流，互通正常。`tests/tunnel.rs` 复现了 hang，标 `#[ignore]` 留作修复用例。

> 这条必须先修好，否则 tssh 用户拿不到加速；但**不影响 tssh-Rust 立项**，因为 tssh-Rust 会用我们自己的 filter，届时一起修。

## 6. 分阶段计划（草案，等 trz 收尾后启动）

| 阶段 | 内容 | 验收 |
|---|---|---|
| **T0** 骨架 | 单 crate、`clap` 参数对齐 `args.go`、`ssh_config` 解析、`~/.ssh` 密钥加载 | `tssh -G host` 输出与 Go 版逐字段一致 |
| **T1** 登录 | 密码/公钥/agent 认证、known_hosts 校验、pty 原始模式、窗口尺寸、信号 | 能 `tssh host` 交互登录并正确转发 Ctrl-C/窗口变化 |
| **T2** 主机选择 | ratatui 列表：搜索、最近、alias/分组、`-p` 端口、`ExOption` | 与 bubbletea 版交互等价（键位表＋手测清单） |
| **T3** 转发与跳板 | 本地/远程 TCP、UDP、X11、ProxyJump 链、socks5 | 每类转发各一条自动化用例（本地 sshd 夹具） |
| **T4** 文件传输 | 内嵌 trzsz-rust：拖拽、`-U`、zmodem、tunnel（**此时修 tunnel**） | 与本仓 `trz` 双向互传 + 拖拽手测 |
| **T5** UDP 加速 | tsshd 协议 + quinn + smux 自研（kcp 视需求） | 与 Go tsshd 互通，弱网下吞吐对比 |
| **T6** 集成与工具 | tmux/iTerm2/WT、主题、通知、expect、`tools_*`、打包 | 三平台安装包 + 手测清单 |

粗估（按 trzsz 的经验：Go 9.5k → Rust 12.1k，约 1.27 倍）：

- 代码量 **≈ 36k 行 Rust**（含测试）
- 工作量 **≈ 65–90 人日**，其中 T5（UDP 加速）占 25–30 人日、T4 占 10、T2 占 8–10
- 风险预算：**Kerberos 与 kcp 建议先标记为可选**，否则工期不可控

## 7. 待决问题（需要拍板）

1. **是否保留 UDP 加速**？不做的话工作量砍一半（T5 整块），但 tssh 的核心卖点就只剩"更好的交互 SSH"。
2. **SSH 库**：`russh`（async，全功能）还是 `ssh2`（同步，简单但功能受限）？影响整个架构。
3. **TUI**：`ratatui` 重写，还是先做一个"非交互 + `ssh alias` 直连"的最小版本？
4. **Kerberos / Pageant / X11 / waypipe** 是否首版必需？（建议首版只做密码/公钥/agent + TCP 转发）
5. tssh-Rust 放哪个仓？（建议新仓 `trzsz-ssh` 的 rust 分支，复用本仓 crate 的 `pty/filter/tmuxcc/tracelog` 部分，先把这块抽成独立 crate 以便两边共用）

## 8. 参考：本仓可复用的模块

| 模块 | 路径 | 复用方式 |
|---|---|---|
| 终端/PTY | `src/pty.rs`（`PtyControl`） | 直接依赖 |
| 文件传输 | `src/filter.rs`（`TrzszFilter`） | 直接依赖 |
| tmux CC 解析 | `src/tmuxcc.rs` | 直接依赖 |
| 原生对话框 | `src/chooser.rs` | 直接依赖 |
| trace 日志 | `src/tracelog.rs` | 直接依赖 |
| 进度条 | `src/progress.rs` | 直接依赖 |

前提：先把它从 bin crate 里抽成**可发布的库 crate**（当前 `lib.rs` 已具备形状，只需补 `pub use` 与文档）。
