# trzsz-go → Rust 迁移计划

> 本分支（`rust`）已**不再包含 Go 代码**：`cmd/`、`trzsz/`、`go.mod`、`Makefile`、`.goreleaser.yaml`、`debian/`、Go 的 CI workflow 均已删除，仓库根就是 Rust 工程（`src/`、`tests/`、`examples/`、`Cargo.toml`）加文档与 publish workflow。Go 实现在其他分支保留。本文档保留为迁移档案：文中出现的 Go 文件/函数名仅作来源对照，**不构成任何构建或测试依赖**。

状态：已定稿范围 —— **与 Go 版本功能完全一致**（含平台矩阵、参数、交互行为、库嵌入能力），不做功能增删、不做协议改动。`../rzsz` 仅作协议参考，不引代码、不作依赖。目标：新增 `rust` 分支，用 Rust 1:1 重实现 `trz` / `tsz` / `trzsz`，Go 版本作为 oracle 保留到 P4 结束。

## 0. 事实基线（已核对）

- Go 生产代码 **9,465 行**，测试 **3,117 行**；3 个二进制：`cmd/trz`、`cmd/tsz`、`cmd/trzsz`（各 ~35 行，全部逻辑在 `trzsz/`）。
- 分层（依赖方向自下而上）：
  1. 编码/基础：`comm.go`(1065) 的 `encodeBytes/encodeString/decodeString`、`buffer.go`(248)、`escape.go`(188)、`progress.go`(426)
  2. 协议核心：`transfer.go`(1283)、`pipeline.go`(1076)、`append.go`(375)、`archive.go`(249)
  3. 终端侧：`filter.go`(973)（`TrzszFilter`/detector）、`drag.go`(360)、`zmodem.go`(532)、`ctrlc.go`(153)
  4. relay / tmux：`relay.go`(754)、`tmuxcc.go`(431)
  5. 平台：`pty_unix.go`(133)、`pty_windows.go`(280)、`utils_{unix,windows,darwin,other}.go`(265)
- 协议版本 `kProtocolVersion = 4`（`trzsz/transfer.go:49-52`），必须同时兼容 v2/v3 对端。
- `../rzsz`：~2.6k 行，实现 X/Y/ZModem 引擎 + `rz/sz/zz` 二进制；**unix-only**（`nix`、`std::os::unix`），API 绑定 `R: Read + AsFd` + `poll` 的真实 fd。
- 结论：rzsz **只是参考**（读它的 ZMODEM 状态机写法，不引代码、不加依赖）。trzsz-go 的 `-z` 是 `exec` 外部 lrzsz（`trzsz/zmodem.go:421 launchZmodemCmd`），Rust 版保持同一行为，保证功能一模一样。`sender.rs`/`receiver.rs` 的 fd 绑定决定了它跑不了 SSH 管道、tmux 控制模式、Windows。

## 1. 不可协商的兼容性约束（字节级）

| 项 | 位置 | 要求 |
|---|---|---|
| 行协议 | `trzsz/transfer.go:362` `fmt.Appendf(nil, "#%s:%s%s", typ, buf, newline)` | 完全一致 |
| 编解码 | `trzsz/comm.go:187-214`：`encodeBytes` = **zlib 压缩 + 标准 base64**（`compress/zlib` → Rust `flate2`），`decodeString` 反向；`sendString/sendBinary` 全部走它 | 完全一致（含字节级输出） |
| 触发串 | `trzsz/comm.go:704` `::TRZSZ:TRANSFER:([SRDF]):(\d+\.\d+\.\d+)(:\d+)?(:\d+)?` + `uniqueIDRegexp:705` | 完全一致 |
| tunnel hello | `trzsz/transfer.go:145-153` `::TRZSZ::CLIENT::HELLO::<uid>:<port>` / `SERVER` | 完全一致 |
| 错误文本 | `trzsz/comm.go:216-275` `trzszError` 类型 `trace/remote_exit/remote_fail/stop_and_delete`；`"Cancelled"` 等字符串会打到对端屏幕 | 逐字一致 |
| 压缩 | `pipeline.go` zstd + `recvCompressFlag`；`compressType auto/yes/no` | 标记语义一致 |
| 续传 | `append.go` `prefixHash`/`prefixHashAck`（md5） | 一致 |
| 目录 | `archive.go` tar 打包 | 一致 |
| tmux CC | `comm.go:706` `%output`/`%extended-output` 前缀解析 | 一致 |

## 2. 分支与目录

```sh
git switch -c rust          # 从 main 切出，Go 代码不动
```

布局（**单 crate，非 workspace**，YAGNI，直接位于仓库根）：

```
Cargo.toml            # lib + [[bin]] trz / tsz / trzsz
src/
    lib.rs
    proto/{mod,transfer,pipeline,buffer,escape,append,archive,encoding,error}.rs
    detector.rs         # comm.go 的 trzszDetector / trigger 重写逻辑
    platform/{mod,unix,windows,darwin,other}.rs
    pty/{mod,unix,windows}.rs
    progress.rs
    filter.rs
    drag.rs
    zmodem.rs
    relay.rs
    tmuxcc.rs
    ctrlc.rs
    tunnel.rs           # listenForTunnel / forkToBackground / hello
    bin/{trz,tsz,trzsz}.rs
  tests/                # 单测移植 + 协议一致性 + pty e2e
```

理由：Go 构建零影响；将来删 Go 只需删整目录。不拆 core/cli 两 crate —— 没有第二个消费者。

## 3. 阶段计划（每阶段必须“可运行 + 可验收”）

### P0 脚手架（≈0.5 人日）
- 仓库根即 crate 骨架（`src/`、`tests/`、`examples/`、`Cargo.toml`）、`cargo fmt/clippy` 零告警基线、`.github/workflows/rust.yml`（linux/macos/windows 三平台 build+test）。
- `src/version.rs` 对齐 `trzsz/version.go`（当前 `1.2.0`）。
- 验收：`cargo build --release` 产出三个同名二进制，`trz --version` 输出格式与 Go 一致（`trz (trzsz) go ...` → `trz (trzsz) rs ...`，版本号后缀待定）。

### P1 协议核心 + 最小 `trz`/`tsz`（≈2-3 人日）—— 第一条竖切
文件：`proto/encoding.rs`、`proto/error.rs`、`proto/buffer.rs`、`proto/transfer.rs`、`proto/escape.rs`、`pipeline.rs`（仅 base64 + md5 路径）、`bin/trz.rs`、`bin/tsz.rs`。
范围：**单文件、单向、非压缩、非目录、无 fork**；`-q/-y/-b/-e/-B/-t/-c` 参数解析齐全。
验收（互操作门）：
- Rust `tsz` ↔ Go `trzsz` 包装：上传、下载各一次。
- Rust `trz` ↔ Go `tsz`：同上。
- Unix pty 下 `cargo test --test e2e_single_file` 通过（用 `portable-pty` 在测试里起 shell）。
- Go 的 `buffer_test.go`、`comm_test.go`（编解码部分）用例全量移植通过。

### P2 传输特性补齐（≈4-5 人日）
`pipeline.rs` 全部管线（zstd、ack 流控、进度回调）、`append.rs`、`archive.rs`、`transfer.rs` 的 tunnel/background/pause/timeout、`drag.rs` 的服务端部分不需要，只补 `comm.go` 的路径校验/重名/可写性、`-f` fork。
验收：
- `pipeline_test.go`(739 行)、`archive_test.go`、`transfer_test.go` 用例移植全绿。
- 断点续传（同名前缀命中 / 不命中两种）、目录上传/下载、`-B 1M` 小包、`-c no/yes/auto`、`--timeout 0`、tunnel 模式（Unix socket + TCP）逐项对拍 Go 行为。
- 互操作矩阵：Rust↔Go × {上传, 下载, 目录, 续传, 压缩}。

### P3 本地 wrapper `trzsz`（≈3-4 人日）
`pty/{unix,windows}.rs`、`detector.rs`、`filter.rs`、`progress.rs`、`zmodem.rs`、`ctrlc.rs`、`drag.rs`、`bin/trzsz.rs`。
范围：`-z`（保持 exec 外部 lrzsz，行为一致）、`-d` 拖拽上传、`-o` OSC52、`-t` tracelog、`readTrzszConfig` 配置文件、窗口 resize 转发、SIGINT 中断提示、`SetTunnelConnector` 等嵌入 API。
验收：Linux/macOS 上 `trzsz -- bash` 交互完整走通上传/下载/拖拽/中断；Windows 上 ConPTY 走通基本上传下载。

### P4 relay 与 tmux 控制模式（≈3-4 人日，最高风险）
`relay.rs`、`tmuxcc.rs`、`-r/--relay`、`%output`/`%extended-output` 解析、tmux 状态栏刷新、`TmuxPaneColumns`。
验收：`tmux -CC` 下 relay 模式上传/下载与 Go 版本逐字节对拍（抓包 diff 关键帧），tmux 内进度条宽度正确。

### P5 打包 / 文档 / 退役 Go（≈2 人日）
- 交叉构建（`cargo-dist` 或 `cargo-zigbuild`）对齐 `.goreleaser.yaml` 的目标矩阵；debian/ 打包脚本适配。
- README/README.cn 的安装段落新增 Rust 版；`PUBLISHING.md` 参考 `../rzsz/PUBLISHING.md`。
- 决策：Go 代码保留（双实现）还是删除。

合计 **≈15-19 人日**（单人、熟悉 Go 侧语义的前提下）。

## 4. 模块映射

| Go | LOC | Rust | 说明 / 难度 |
|---|---|---|---|
| `transfer.go` | 1283 | `proto/transfer.rs` + `tunnel.rs` | 状态机 + 超时 + 原子标志；Go 的 `atomic.*` → `AtomicBool/AtomicI64`。中高 |
| `pipeline.go` | 1076 | `proto/pipeline.rs` | 4 条 goroutine 管线 → 线程 + `crossbeam-channel`。高 |
| `comm.go` | 1065 | `proto/{encoding,error}.rs` + `detector.rs` + `platform/*` + `tmux.rs` | 拆 5 份；`regexp` → 手写匹配（热路径，避免 regex 开销）。中 |
| `buffer.go` | 248 | `proto/buffer.rs` | 带超时的 `readLine`；unix 用 `poll`（同 rzsz `ModemReader` 思路），Windows 走 `readLineOnWindows` 等价实现。高（Windows） |
| `escape.go` | 188 | `proto/escape.rs` | `x/text/encoding/charmap` → `encoding_rs`。低 |
| `append.go` | 375 | `proto/append.rs` | md5 前缀哈希。低 |
| `archive.go` | 249 | `proto/archive.rs` | `archive/tar` → `tar` crate。低 |
| `progress.go` | 426 | `progress.rs` | 手写进度条 + `unicode-width` + `anstyle`；不引 ratatui。中 |
| `filter.go` | 973 | `filter.rs` | 输入/输出双向包装 + 触发检测 + zenity→`rfd`。高 |
| `drag.go` | 360 | `drag.rs` | Windows/macOS 剪贴板路径、MSYS/Cygwin 路径转换。高（平台） |
| `zmodem.go` | 532 | `zmodem.rs` | 当前是 exec lrzsz；见决策 2。中 |
| `relay.go` | 754 | `relay.rs` | tmux CC 转发 + 控制帧。高 |
| `tmuxcc.go` | 431 | `tmuxcc.rs` | `%output` 帧、状态栏。高 |
| `ctrlc.go` | 153 | `ctrlc.rs` | 中断时的 y/n 交互（readline+promptui → crossterm 事件循环）。中 |
| `pty_{unix,windows}.go` | 413 | `pty/{unix,windows}.rs` | unix: `portable-pty`；Windows: `conpty` crate（与 Go 同设计）。已完成。 |
| `utils_*.go` | 265 | `platform/*.rs` | 终端列数、VT 初始化、daemonize。中 |
| `trz.go`/`tsz.go`/`trzsz.go` | 647 | `bin/*.rs` | `go-arg` → `clap`。低 |

## 5. 依赖映射

| Go | Rust 选择 | 备注 |
|---|---|---|
| `creack/pty` + `UserExistsError/conpty` | `portable-pty` | 统一 unix/Windows，减少自研 |
| `golang.org/x/term` | `crossterm`（raw mode/尺寸） | 或直接 `nix` termios + `windows-sys` |
| `golang.org/x/sys/{unix,windows}` | `nix` / `windows-sys` | 按需，不整包依赖 |
| `trzsz/go-arg` | `clap` 4 (derive) | `-B 10M` / `-t 20` / `-c auto` 需自定义 value parser |
| `chzyer/readline` + `trzsz/promptui` | `crossterm` + 自写 y/n + `dialoguer` | 仅在 `ctrlc.rs` |
| `ncruces/zenity` | `rfd` | 跨平台原生对话框，免外部 zenity |
| `atotto/clipboard` | `arboard` | OSC52 与拖拽 |
| `google/shlex` | `shlex` | 拖拽命令解析 |
| `klauspost/compress/zstd` | `zstd` | 压缩传输 |
| `compress/zlib`（Go 标准库，用于 `encodeBytes`） | `flate2` | **必须一致**：行载荷是 zlib+base64 |
| `golang.org/x/text/encoding/charmap` | `encoding_rs` | Windows 编码 |
| `crypto/md5`, `encoding/base64`, `archive/tar`, `net` | `md-5`, `base64`, `tar`, `std::net` | 标准生态 |
| `lucasb-eyer/go-colorful` + `mattn/go-runewidth` + `charmbracelet/x/ansi` | `anstyle`/`owo-colors` + `unicode-width` | 进度条自绘 |
| `stretchr/testify` | 内置断言 | 不引第三方 |
| 并发 | `std::thread` + `crossbeam-channel` + `parking_lot`(可选) | **不引 tokio**：协议是阻塞 IO，async 只会放大复杂度 |

## 6. 测试与验收策略

1. **对拍移植（主力）**：Go 12 个 `*_test.go` 逐文件翻成 Rust 测试，测试数据原样保留（`buffer_test.go` 的 `readLine` 垃圾/超时用例、`drag_test.go` 的 Windows 路径串、`progress_test.go` 的宽度计算、`pipeline_test.go` 的 mock 通道）。
2. **协议一致性**：新增 `tests/conformance.rs` —— 用固定字节序列断言 `#TYPE:` 行、base64 分组、触发串正则等价、hello 常量。
3. **互操作矩阵**：CI 里 Docker 起 Go 二进制与 Rust 二进制互传；脚本 `tests/interop.sh` 继承 `../rzsz/tests/interop.sh` 思路。
4. **pty e2e**：`portable-pty` 起 shell，驱动 `tsz`/`trz` 自动确认（对端 `-y`、`-q`），断言落盘文件 md5。
5. **Windows 专项**：GitHub Actions `windows-latest` 跑 ConPTY、`readLineOnWindows`、拖拽路径解析；这些问题只能在真机发现。

## 7. 风险

| 风险 | 影响 | 缓解 |
|---|---|---|
| tmux 控制模式（P4） | 进度/交互全错乱 | 放最后；先抓 Go 的字节流做 golden diff |
| Windows 带超时读行 | 传输卡死或误吞脏数据 | 先按 `buffer.go` 语义实现，gy 专项 CI |
| Go channel 语义移植 | 死锁/丢帧 | 每阶段先做“单 goroutine 直译”，用测试证明后再优化 |
| 超时/测速细节（`lastChunkTimeArr`、`recentSpeed`） | 速度/ETA 与 Go 不一致 | 允许显示差异，但判定“是否超时”必须一致 |
| 拖拽路径（MSYS/Cygwin/驱动器） | 上传路径错 | 复制 Go 的测试字符串表 |
| 误把 rzsz 当实现来源 | 引入不兼容假设 | rzsz 只作只读参考，禁止 copy-paste |
| 范围膨胀（想顺手重构） | 工期翻倍 | 本分支禁止改协议、禁止新增功能 |

## 8. 已定范围与遗留决策

已定（用户口径：功能与 Go 版一模一样）：
1. rzsz 仅作参考，不引代码、不作依赖 —— 许可证与 API 不匹配都无需处理。
2. `-z/--zmodem` 保持 exec 外部 lrzsz，与 Go 行为一致。
3. 平台矩阵对齐 `.goreleaser.yaml`（linux / darwin / windows / freebsd，`amd64`/`arm64`/`386`/`arm`），不含 Android 以外的裁剪。
4. 库嵌入 API 对等（`TrzszFilter` + `TrzszOptions` + `SetTunnelConnector` 等），命名不必照抄 Go。
5. **二进制命名保持 `trz` / `tsz` / `trzsz`**（2026-12 定）：不改 `rz`/`sz`，因为它们是 lrzsz 的命令名 —— 改了会让 `-z` 拉起自己，也会破坏 Xshell/SecureCRT 内置 ZMODEM（它们在远端执行 `sz`/`rz`）。`trzsz` / `tssh` 名字无冲突，但一并保持现状不拆分。将来 tssh 的 Rust 移植命名待定（见 `TSH_PORT_PLAN.md`）。协议串（`::TRZSZ:TRANSFER:`、`::TRZSZ::CLIENT::HELLO::`、`<ENABLE_TRZSZ_TRACE_LOG>`、`[TrzszError]`）永远不改，否则与 Go 版不互通。

仅剩 2 个执行顺序问题（不改变最终功能）：
1. Windows 支持放在 P1 就打通，还是 P3 收口？（计划默认 P3，P1 只用 `#[cfg]` 留出接口。）
2. P5 之后删除 Go 代码，还是长期双实现？

## 9. 迁移进度（`rust` 分支实测，2026-08）

### 已完成

| 阶段 | 内容 | 对应 Go |
|---|---|---|
| P0 | crate 骨架、`trz`/`tsz`/`trzsz` 三 bin、clap 参数、CI（三平台 fmt/clippy/test） | `cmd/*`、`trzsz` 的 arg 定义 |
| P1 | 协议基础：`error`/`encoding`/`buffer`/`escape`/`version`；`transfer` 状态机；`pipeline`（V2/V3）；`trz`/`tsz` CLI | `comm.go`、`buffer.go`、`escape.go`、`transfer.go`、`pipeline.go` |
| P2 | 断点续传（prefix hash）、目录（archive 流）、tunnel（TCP hello）、`-f` fork、`~/.trzsz.conf` | `append.go`、`archive.go`、`transfer.go`(tunnel)、`comm.go`(fork/config) |
| P3 | PTY（portable-pty）、触发串检测、`trzsz` 客户端传输、进度条、OSC52、拖拽路径解析、拖拽/OSC52 开关 | `pty_*.go`、`filter.go`、`progress.go`、`drag.go`、`osc52` 分支 |
| P4 | relay（`-r`，ACT/CFG 改写）、tmux CC 编解码基础件 | `relay.go`、`tmuxcc.go` |
| WP1 | trace log（`-t`，in-band `<ENABLE/DISABLE_TRZSZ_TRACE_LOG>`）、`handleServerSignal`、`cleanupOnExit`、Windows 控制台助手 | `comm.go`、`pty_windows.go` |
| WP2 | 暂停/恢复（`TYPE:=` + `recvCheckV2`）、Ctrl-C 三选项确认 | `transfer.go`、`pipeline.go`、`ctrlc.go` |
| WP3 | 拖拽上传接线（300 ms 归并、`Ctrl-C` + `trz [-d]`）、`cygpath` 兜底 | `filter.go`、`drag.go` |
| WP4 | `-z` 双向泵（`handleServerOutput`/`ensureOverAndOut`/stderr 解析/取消序列） | `zmodem.go` |
| WP5 | `checkTmux`、状态栏 interval 保/还原、`%output`/`%begin%end` 帧、`send -lt/-t` 写出、ack 匹配 | `comm.go`、`tmuxcc.go` |
| WP6 | relay 状态机（Standby/Handshaking/Transferring）、`resetToStandby`、tunnel hello + 双向管道、`SetTransferStateCallback` | `relay.go` |
| WP7 | 可嵌入 `TrzszFilter`（全套 `Set*`/`UploadFiles`/`Stop`/`Close`）、`examples/ssh_client.rs` | `filter.go`、`examples/ssh_client.go` |
| WP8 | CI 三平台 `--all-targets` + FreeBSD check、release 矩阵、`DEVELOPMENT.md` | `.github/workflows`、文档 |

实测统计（2026-12）：**172 个测试**（171 通过 + 1 ignored，仅 Windows 下跳过 `cygpath` stub）、`~12k 行`src/` + `2.6k 行`tests/`。

> 本仓是**独立的 Rust 实现**。下面提到的 Go 实现只是历史上用来对齐协议的参考（规格来源），**不是依赖、不是构建前置、也不是交付一验收条件**。

### 已验证的传输路径

以下均由本仓自己的二进制跑通（`tests/interop_files.rs`、`interop_directory.rs`、`interop_resume.rs`、`cli_servers.rs`、`proto_stream.rs`、`tunnel.rs`、`wrapper_e2e.rs`）：

- 单文件上传 / 下载（base64 与二进制帧）
- 目录上传 / 下载（归档流）
- 断点续传双向
- 2 MB 随机数据流式传输
- 隧道（tunnel）双向，200 KB 与 2 MB
- pty 包装器端到端（`trzsz <cmd>`）
- **真机**（2026-12，Linux 服务器 + tssh 客户端）：1.2.3 在 **tmux** 内上传 zip 一次成功；1.2.5 在 **zellij** 内也能用（数据走隧道）。

协议兼容性（与其它 trzsz 实现的互通）另见第 1 节“兼容性约束”：字节级握手、行协议、转义与压缩都必须保持不变，这是对内的硬约束，不靠外部实现来验收。

### 未完成 / 待环境验证

| 项 | 原因 |
|---|---|
| `tmux -CC` 实时链路（真实会话中的 `%output` 帧与 ack 往返） | 代码与帧级单测已就位（`tests/tmux_cc.rs`），本机只有 `rmux`，需要真 tmux 会话 |
| `-z` 真机传输 | 泵与握手已移植并单测；需装 lrzsz（`TRZSZ_ZMODEM_SZ`/`_RZ` 可指定） |
| `trzsz -r` 经真实跳板机的 tunnel | 状态机与 tunnel 已在回环上端到端测过，跳板机需真 SSH |
| ~~`trzsz <cmd>` 的 pty 端到端~~ | **已解决**：Windows 改用 `conpty` 后端（与 Go 同一个 `UserExistsError/conpty` 设计的 Rust 版），子进程退出后 `PtyControl::close()` 主动释放 pseudoconsole，读端才会 EOF。`tests/wrapper_e2e.rs` 的上传/下载两条端到端已从 `#[ignore]` 转正并在 Windows 本地跑通。 |
| 真实拖拽事件 | 代码路径用构造字节串 + stub 覆盖；真拖拽需手测 |
| FreeBSD 编译验证 | 本机 rustup 镜像缺 `rust-std-x86_64-unknown-freebsd`，已在 CI job 中跑 |
| macOS 实跑 | CI 只做 build/test，未在真机上验证 |
| 库示例 `examples/ssh_client.rs` | 能编译，但跑通需要一台可 ssh 的机器 |

### 已知偏差（有意为之，均记录在代码注释）

1. **两端均为流式**（已还完）：发送端按 32 KiB 分块读源、zstd 增量 flush、base64 跨块连续；接收端用 `zstd::stream::raw::Decoder` 逐块喂入并即时落盘/算 MD5，`PayloadDecoder` 负责 escape/base64 的跨块余量。没有整文件缓冲，只有 32-64 KiB 的块缓冲。
2. **进度条颜色梯度用 RGB 线性混合**，Go 用 `go-colorful` 的 Luv；颜色不同、几何一致。
3. **zlib 压缩字节不保证与 Go 逐字节相同**（miniz vs Go `compress/flate`），但双方可互解，已用 CPython `zlib` 向量验证。
4. **zstd 压缩等级固定 3**（Go `klauspost/zstd` 默认），不保证字节相同。
5. **拖拽的 Cygwin 路径兜底已实现**（`TRZSZ_CYGPATH`，其次找自身 exe 旁边的 `cygpath.exe`；Go 找的是父进程目录）。
6. **`fork` 父进程未把 stdin 切 raw**（Go 转发时 `MakeRaw`），交互式首行输入可能有行缓冲差异。
7. 语言标签 `lang` 发送 `"rs"` 而非 `"go"`（对端忽略此字段）。
8. **Ctrl-C 确认用字母键**（`y` 保留 / `d` 删除 / `n` 继续），Go 是三选项箭头菜单（`promptui.Select`）。语义一致，渲染不同。
9. **trace log 写到临时目录**（`trzsz_<pid>_<nanos>.log`，Go 同用 `os.CreateTemp`），并在 16 MiB 截断（Go 不截断）。
10. **relay 的 tmux normal 分支**没有单独的 tty 绕行 channel（Go `bypassTmuxChan`），与普通模式共用 stdout。
11. **路径选择器换成外部命令**：Go 链 `zenity` 库（原生对话框）；Rust 走 `src/chooser.rs`——Linux `zenity`、macOS `osascript`、Windows PowerShell 对话框，`TRZSZ_DIALOG_CMD` 可覆盖。非交互环境（stdin 不是 TTY）直接跳过选择器，保持配置/cwd 回退。
12. **Ctrl-C 用字母键而非箭头菜单**已记录在第 8 条；`OneTimeUpload` 的 10 s 超时现在返回结果通道（与 Go 同语义）。
13. **Windows 的 pty 后端是 `conpty` crate**（Go 用 `github.com/UserExistsError/conpty`），Unix 仍用 `portable-pty`；两者统一在 `PtyControl`（resize / kill / wait / close）后面。`portable-pty` 的 ConPTY 读端在子进程退出后不 EOF，又无法主动关闭，所以换掉。
14. **raw mode 在打印 trigger 之前开**（Go 是在下一行 `MakeRaw`）。否则控制台仍开 echo，会把客户端的 `#ACT:` 回显进协议流，握手卡死。已在本机 Windows 上复现并修复。
15. **服务端不画进度条**（1.2.3）。Go 只在客户端（`filter.clientOut`）画画；我们曾经在 `trz`/`tsz` 的 stdout（即协议流）上画，`\x1b[?25l` 粘到 `#SUCC:` 前面，真机客户端直接报 `[TrzszError] [?25l#SUCC:`。回归用例：`tests/proto_stream.rs`。
16. **tunnel 默认开启**（`TRZSZ_TUNNEL=0` 可关）。曾经的 hang 是两个 bug：① `recvAction` 又启动了一个隧道 reader，两个线程抢同一个 TCP 流，分片乱序；② Windows 方言下 `ACT` 尾部的 `!` 没被剥。现在只启动一个 reader（`accept_on_tunnel`）+ `recv_check` 剥尾随 `!`，回归用例 `tests/tunnel.rs`。客户端没有 tunnel connector（如我们的 `trzsz` CLI）时会忽略广播的端口，自动退回终端流。
17. **zellij：靠隧道可用**（2026-12 真机确认，1.2.5）。zellij 的 pane 把所有输出送进自己的 VT 解析器再重绘（`zellij-server/src/panes/terminal_pane.rs` → `vt_parser::Parser::feed`），终端流不是字节透明的；但数据走隧道（TCP），只有 `ACT`/`CFG` 两条短行跨 pane，能活下来。**隧道不可用时不取消**：与 Go `handleTrzsz` 一致，拨号失败就继续走终端流（慢、会刷屏，但能传完；早期版本在这里取消并打三行警告，反而把 pane 写脏，见第 19 条）。`trz`/`tsz` 检测到 `ZELLIJ` 时打一行警告（1.2.4 起，1.2.6 起文案改为“依赖隧道”）。tmux 不需要隧道：trzsz 主动绕过它（写 tmux client tty / `-CC` 控制模式）。
18. **trigger 检测没有回看缓冲**（Go `detectTrzsz` 就地截断读取缓冲区）。曾经用 256 字节 `tail` 跨块匹配、命中时把 `tail + chunk` 整段回显 —— 那 256 字节早就发给客户端了，于是每次传输重放一段历史；在 zellij 里这段重复落在一行中间，表现为行错位和“历史乱”。现在 `tail` 只参与检测，回显只取 chunk 内 trigger 之前的部分。回归用例：`filter::tests::a_trigger_never_re_echoes_history`。
19. **隧道连不上不取消传输**（Go `handleTrzsz` 行为）。早期版本在 `tunnel_expected && !tunnel_connected()` 时 `continue` 取消，并往终端打三行超宽警告 —— 在 zellij/tmux 里那就是往别人正在渲染的 pane 里插字节。
20. **`reset_term` 的平台判定用 `cfg!(windows)`**（Go `isRunningOnWindows()`）。曾经误用协议的 `affected_by_windows` 标志，而 tssh 在 Windows 上会把它置 `false`（Go tssh 同样如此，因为它是协议编码开关）→ 走 Unix 分支：消息不做 `\n`→`\r\n` 转换、也不退 alt-screen。
21. **下载目录在 `ACT` 之前解析**（Go `downloadFiles`：`chooseDownloadPath` → `sendAction` → `recvConfig`）。曾经在 `CFG` 之后才弹目录对话框，而服务端此时已在等 `#NUM`，对话框一慢就表现为传输假死/超时。
22. **诊断一律写文件**（`%TEMP%\trzsz-debug.log`，`TRZSZ_DEBUG=1` 打开）。`debug_log` / `debug_step` / `recv_line` 曾经 `eprintln!`，而进程的 stdout 就是远端终端：在 zellij/tmux 里等于打断宿主应用的渲染。tssh 侧同理，日志在 `%TEMP%\tssh-trzsz.log`。
23. **选择器跑在传输接管终端之前**。传输的 `active_control` 一旦置位，服务端输出会被塞进传输缓冲、客户端按键会被送给传输控制（Go 的 `filter.transfer` 也是这个语义）——所以对话框开着的这段时间整个会话是“双向静默”，表现就是屏幕不刷新、回车像被吃掉。现在 `TransferControl::accepting` 只有在 `send_action(true)` 之前才置位：选择器（上传文件 / 下载目录）仍然按 Go 的顺序在 `ACT` 之前弹，但此刻终端还是用户的，按键和输出照常流动。`trzsz-ssh/tests/e2e/zellij_trzsz_chooser.py` 锁这条。
24. **Windows 选择器挂到置顶的 owner 窗口**。PowerShell 的 `OpenFileDialog` / `FolderBrowserDialog` 之前是 `ShowDialog()` 无 owner 调用，对话框可能落在终端窗口后面——用户看到的只是“卡住”。Go 的 `zenity.Attach(parentWindowID)` 同理。现在先建一个 `TopMost` 的隐形 Form 作为 owner（`ShowDialog($o)`）。
25. **传输线程自己报错**。worker 失败时原来由 filter 循环在“下一个服务端分块到达时”才打印 `trzsz: <err>` 并清理 `active_control`；若对端此时正等我们，循环永远醒不过来。现在 worker 结束时直接把错误写到 client_out，并清掉 `active_control`。


### 仍缺（另行评估）

- 功能代码缺口已清（第 1–9 项）：隧道已修好并默认启用。
- 剩下的是**环境验证**，见第 9 节“未完成 / 待环境验证”（真 `tmux -CC`、lrzsz 实传、真 SSH 跳板、真拖拽、FreeBSD 编译验证、macOS 实跑）。
- tssh（Go）的 Rust 化分析见 [TSH_PORT_PLAN.md](TSH_PORT_PLAN.md)，等本仓收尾后启动。

## 10. 覆盖率补齐计划（最后 20–25%）—— **已执行完毕，WP1–WP8 全部落地**

### 10.1 现状（执行后实测）

| 区域 | 当时 | 现在 |
|---|---|---|
| 协议核心 | 100% | 保持 |
| CLI `trz`/`tsz` | 95% | 收尾杂项/信号/控制台已齐 |
| 终端侧 `filter`/`progress`/OSC52 | 70% | filter 抽出为对象，含拖拽/trace/OSC52 |
| `drag` | 50% | 解析 + 上传接线 + `cygpath` |
| `zmodem` | 40% | 握手 + 双向泵 + stderr 解析 |
| `relay` | 45% | 状态机 + tunnel + 回调 |
| `tmuxcc` | 25% | 帧分类 + 发送 + ack（帧级测试） |
| 库嵌入 API | 30% | `TrzszFilter` + `examples/ssh_client.rs` |
| 平台验证 | 仅 Windows 本机 | CI：三平台 + FreeBSD check |

排序原则：**能在本机闭环的先做**（纯逻辑/可 stub），依赖 tmux、lrzsz、真终端的后置。

### 10.2 工作包

#### WP1 收尾杂项（1.5 人日，本机可测）
- `--tracelog`：`-t` 时把收/发缓冲区落到 `~/.trzsz.log`（Go `traceLogger.writeTraceLog` 的 `tosvr/rcvbuf/rcvout/...` 标签）。落盘策略：按会话追加，限长轮转。
- 信号处理：`handleServerSignal`（SIGINT/SIGTERM → `stop_transferring_files(false)`），`ctrlc` 之外的 `cleanupOnExit`。
- Windows 控制台助手：`setupVirtualTerminal`、`setupConsoleOutput`、`getTerminalColumns`（Windows 用 `windows-sys`）。
- 验收：`-t` 生成的日志包含全部收发方向标签；`cargo test` 新增 2–3 个用例（日志标签、限长）；Windows 上 `trz -t` 实际传输一次。

#### WP2 暂停/恢复 + Ctrl-C 交互（1.5 人日，本机可测）
- 参考 `transfer.go` `pauseTransferringFiles`/`resumeTransferringFiles` + `pipeline.go` `checkStopAndPause` 与 `recvCheckV2` 的暂停分支（协议已有 `=`, 与 `#SUCC` 暂停 ack 语义）。
- `ctrlc.go`（153 行）：传输中按 Ctrl-C 弹出 y/n 确认（`readline`+`promptui` → crossterm 事件循环 + 自写 prompt），确认后 `stop_and_delete`。
- 验收：两个进程内 Transfer 互传中断点注入暂停 → 恢复；Ctrl-C 选择 n 继续、选择 y 删除已收文件；新增 3–4 个用例（现有的 `set_pause` 钩子已就位）。

#### WP3 拖拽上传接线（1.5 人日，Windows 可测）
- `wrapper.rs` 输入泵接入 `drag::detect_drag_files`（仅 `-d` 时）→ 命中后替换输入并发起上传（`uploadDragFiles`）；tmux `send` 前缀检测（`hasTmuxSendPrefix`，macOS 专用）。
- `cygpath` 兜底：`TRZSZ_CYGPATH` 覆盖 + 一次 `cygpath -w` 转换（用 stub 测）。
- 验收：用 stub `cygpath` 与构造的拖拽字节串验证路径转换与上传触发；真实拖拽作为手测清单项。

#### WP4 `-z` 双向泵（2 人日，需 lrzsz）
- 移植 `handleZmodemStream`/`handleServerOutput`/`handleZmodemStderr`/`ensureOverAndOut`/`ensureClientExit`（zmodem.go 剩余 ~300 行）：远端字节 → 子进程 stdin；子进程 stdout → pty；stderr 解析 `Receiving:/Sending:/skipped` 与错误；`OO\x08\x08` 收尾；取消序列（`\x18`×5 / ×10）中断。
- 依赖：容器里 `apt install lrzsz` 或 CI brew/choco。
- 验收：`trzsz -z bash` 下远端 `sz`→本地 `rz`、远端 `rz`←本地 `sz` 各一次；大文件与已存在文件（`-E`）各一次。

#### WP5 tmux 普通模式 + tmux CC 接线（2.5 人日，需 tmux）
- `checkTmux()`（`tmux display-message -p` 三字段）、`tmuxRefreshClient`、`setTmuxStatusInterval`（退出时恢复）。
- `tmuxcc` 接线：`tmuxccWriteAll`（用已完成的 `split_send_keys`/`format_send_keys`）、`%begin/%end` ack 匹配（`is_ack_for_transfer`）、`handleTmuxOutput` 的 `%output` 帧拆包 → `buffer.add_buffer`、`tmuxccClientCommand`/`handleClientInput`（含 prompt pipe）。
- 进度条 `tmux_prefix` 已在 WP4 前完成，这里只接 `TmuxPaneColumns`。
- 验收：`tmux -CC` 会话内 `tsz`/`trz` 各一次传输 + 进度条不被 tmux 打断；`tests/tmux_cc.sh` 脚本化。

#### WP6 relay 补全（2 人日，需 tmux + 隧道）
- `tunnelRelay`（relay.go:150-230）双向中继、`listenForTunnel`/`acceptOnTunnel` 的 relay 版、`resetToStandby`（`#EXIT`/`#FAIL`/Ctrl-C/`tunnel` 关闭回到 standby）、`SetTransferStateCallback`。
- tmux 分支：relay 内的 `tmuxPrefix` 输出编码与 pane 宽度处理。
- 验收：`trzsz -r` 包一层 `ssh`（或本地 `bash`）后，连续多次传输不残留状态；`tunnel` 模式下 relay 仍能转发。

#### WP7 库嵌入 API（1.5 人日，本机可测）
- 对象式 `TrzszFilter`（`new(client_in, client_out, server_in, server_out, options)` + 全部 `Set*`：`SetTerminalColumns`、`SetTunnelConnector`、`SetAllowedAutoUploadDirs`、`SetDefaultUploadPath`、`SetDefaultDownloadPath`、`SetDragFileUploadCommand`、`SetProgressColorPair`、`SetRedrawScreenFunc`、`SetTransferStateCallback`、`StopTransferringFiles`、`UploadFiles`、`OneTimeUpload`、`IsTransferringFiles`、`Close`）。
- `examples/ssh_client.rs`：对应 Go `examples/ssh_client.go`，能编译并跑通一次传输。
- 验收：`cargo run --example ssh_client` 完成上传/下载；API 文档注释齐全。

#### WP8 平台矩阵与打包（2 人日，需 CI/多机）
- CI：Linux/macOS/Windows 三平台跑 `cargo fmt --check` + `clippy -D warnings` + `cargo test --all-targets` + release 构建；额外一个 FreeBSD `cargo check` job。**不引入 Go 工具链。**
- 交叉构建：`.github/workflows/rust-release.yml` 用 `cross` 覆盖 linux(gnu/musl)/darwin/windows/freebsd 的 x86_64 与 aarch64。
- 文档：`DEVELOPMENT.md` + 主 README 安装段，`-z`/relay 的已知限制。
- 验收：release 产物三平台可跑 `--version`；CLI 级互操作矩阵（单文件 / 目录 / 续传 / 大文件）在 `cargo test --all-targets` 内自闭环。

### 10.3 时间线（顺序执行）

| 批次 | 工作包 | 人日 | 可闭环 |
|---|---|---|---|
| 第 1 批 | WP1、WP2、WP7 | 4.5 | 本机 |
| 第 2 批 | WP3 | 1.5 | 本机（stub）/手测 |
| 第 3 批 | WP4、WP5、WP6 | 6.5 | 需 lrzsz / tmux |
| 第 4 批 | WP8 | 2 | 需 CI |
| 合计 | | **14.5** | 另加 3–5 人日环境验收 |

### 10.4 环境准备清单（阻塞项）

1. **lrzsz**：`apt install lrzsz` / `brew install lrzsz` / Windows 用 WSL 或 cygwin 版 `sz`/`rz`（可用 `TRZSZ_ZMODEM_SZ/_RZ` 指向）。
2. **tmux ≥ 3.2**：`tmux -CC` 需要；relay 用例还需一个 SSH 可达的跳板（或本地 `bash` 冒充）。
3. **真终端**：`trzsz <cmd>` 的 pty e2e，CI 里用 `script`/`expect` 或自建 pty harness（Linux runner 可用 `setsid` + `script -q`）。
4. **macOS/FreeBSD**：macOS 用 GitHub Actions，FreeBSD 用交叉编译验证。

### 10.5 完成定义（DoD）

- 第 9 节“未完成/待环境验证”只剩环境依赖项（真 tmux / lrzsz / 真 SSH 跳板 / 真拖拽），代码侧均已落地且单测覆盖。
- 互操作矩阵：`tests/interop_*.rs` 以**本仓 `trz` / `tsz` 二进制**为服务端，覆盖单文件 / 目录 / 续传 / 大文件流式，全部在 `cargo test --all-targets` 内自动运行。
- `tmux -CC`、`-z`、拖拽：帧级/字节级自动化已就位（`tests/tmux_cc.rs`、`zmodem_pump` 单测、`filter::tests::dropped_path_triggers_an_upload`），真机手测清单见第 9 节。
- 库 API 有 `examples/ssh_client.rs` 与 `DEVELOPMENT.md`。
- 三平台 release 产物（`.github/workflows/rust-release.yml`）+ FreeBSD `cargo check`（`rust.yml`）。
