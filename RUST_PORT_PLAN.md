# trzsz-go → Rust 迁移计划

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

布局（**单 crate，非 workspace**，YAGNI）：

```
rust/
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
- `rust/` 骨架、`cargo fmt/clippy` 零告警基线、`.github/workflows/rust.yml`（linux/macos/windows 三平台 build+test）。
- `rust/src/version.rs` 对齐 `trzsz/version.go`（当前 `1.2.0`）。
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
- README/README.cn 的安装段落新增 Rust 版；`rust/PUBLISHING.md` 参考 `../rzsz/PUBLISHING.md`。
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
| `pty_{unix,windows}.go` | 413 | `pty/{unix,windows}.rs` | unix: `nix::pty`；Windows: ConPTY（`portable-pty` 覆盖）。高（Windows） |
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
2. **协议一致性**：新增 `rust/tests/conformance.rs` —— 用固定字节序列断言 `#TYPE:` 行、base64 分组、触发串正则等价、hello 常量。
3. **互操作矩阵**：CI 里 Docker 起 Go 二进制与 Rust 二进制互传；脚本 `rust/tests/interop.sh` 继承 `../rzsz/tests/interop.sh` 思路。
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

实测统计（`cargo test -- --list` / 行数实测）：**102 个测试**（100 通过 + 2 ignored）`、`6.9k 行`src/` + `1.5k 行`tests/`、`22 个提交`、release 二进制 `trz` 1.8 MB / `tsz` 1.8 MB / `trzsz` 1.5 MB。

### 已用 Go 真机对拍的路径

- 单文件上传 / 下载（base64 与 Windows `"!\n"` 帧）
- 目录上传（Rust 归档 → Go `trz` 解包）/ 下载（Go `tsz -d` 归档 → Rust 解包）
- 断点续传双向（Rust 发送端 / Rust 接收端 各自对 Go）
- 2 MB 随机数据流式上传（验证流式发送与 Go 接收端的兼容性）
- 自身 CLI 当服务端（`tests/cli_servers.rs`）

对拍方法：`TRZSZ_GO_TRZ` / `TRZSZ_GO_TSZ` 指向 Go 二进制，测试自动启用，否则跳过。

### 未完成 / 待环境验证

| 项 | 原因 |
|---|---|
| `trzsz -r` 的 tunnel relay、tmux CC 实时链路（`%output` 帧、`%begin/%end` ack、`resetToStandby`） | 需要真实 `tmux -CC` 会话 |
| `trzsz <cmd>` 的 pty 端到端（`tests/wrapper_e2e.rs` 标 `#[ignore]`） | ConPTY 启动发 `\x1b[6n` 询问光标位置，管道环境不应答会阻塞 |
| 拖拽上传接线（`uploadDragFiles`） | 需交互终端与真实拖拽事件 |
| `-z/--zmodem` 的**进程接线** | 按第 8 节决策保持 exec 外部 lrzsz；握手检测（`src/zmodem.rs`）已移植并覆盖 Go 的全部用例，剩下的是 `rz`/`sz` 的 spawn 与双向管道（需装 lrzsz 才能验证） |
| `-e` escape-all 全量回归、`tmux_pane_width` 自适配 | 同上，依赖真终端 |

### 已知偏差（有意为之，均记录在代码注释）

1. **两端均为流式**（已还完）：发送端按 32 KiB 分块读源、zstd 增量 flush、base64 跨块连续；接收端用 `zstd::stream::raw::Decoder` 逐块喂入并即时落盘/算 MD5，`PayloadDecoder` 负责 escape/base64 的跨块余量。没有整文件缓冲，只有 32-64 KiB 的块缓冲。
2. **进度条颜色梯度用 RGB 线性混合**，Go 用 `go-colorful` 的 Luv；颜色不同、几何一致。
3. **zlib 压缩字节不保证与 Go 逐字节相同**（miniz vs Go `compress/flate`），但双方可互解，已用 CPython `zlib` 向量验证。
4. **zstd 压缩等级固定 3**（Go `klauspost/zstd` 默认），不保证字节相同。
5. **拖拽的 Cygwin 路径兜底**（Go 调 `cygpath`）未实现，只做 MSYS `/c/...` 转换。
6. **`fork` 父进程未把 stdin 切 raw**（Go 转发时 `MakeRaw`），交互式首行输入可能有行缓冲差异。
7. 语言标签 `lang` 发送 `"rs"` 而非 `"go"`（对端忽略此字段）。
