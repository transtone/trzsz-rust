## trzsz (Rust) – 为本地终端提供原生 trzsz 支持

[![MIT License](https://img.shields.io/badge/license-MIT-green.svg?style=flat)](https://choosealicense.com/licenses/mit/)

`trzsz` 的 Rust 实现：远端用 `trz` / `tsz`，本地用 `trzsz` 包装命令。与其它
trzsz 实现使用相同的协议（协议版本 2 / 3 / 4），因此 Rust 客户端可与任意兼容
服务端互通。

_想了解 `trzsz ( trz / tsz )` 是什么、用起来什么感觉，请看
[https://trzsz.github.io/cn](https://trzsz.github.io/cn)。_

### 安装

从源码构建（Rust 1.85+）：

```sh
cd rust
cargo build --release
# rust/target/release/{trz,tsz,trzsz}
```

Linux（glibc / musl）、macOS、Windows、FreeBSD 的预编译包由
`.github/workflows/rust-release.yml` 产出。

本地机器把 `trzsz` 放进 `PATH`，远端机器把 `trz` 与 `tsz` 放进 `PATH`。

### 使用

```sh
# 本地：包装 ssh 会话
trzsz ssh user@host

# 本地：经过跳板机（跳板机上也要有 trzsz）
trzsz -r ssh user@host

# 远端
tsz file.txt dir/    # 下载到本地
trz                  # 上传
```

包装器参数：`trzsz [-h] [-v] [-r] [-t] [-d] [-z] [-o] 命令行`
（`-t` 调试日志、`-d` 拖拽上传、`-z` zmodem lrzsz、`-o` OSC52 剪贴板、
`-r` 中继模式）。

### 功能

- 单文件、目录（归档流）、断点续传（前缀哈希）、隧道传输
- 传输中暂停 / 恢复，Ctrl-C 确认后停止（可保留或删除已收文件）
- 进度条、OSC52 剪贴板、拖拽上传
- `tmux` 普通模式与 `tmux -CC`（控制模式）
- 可嵌入的 `TrzszFilter`，便于自己写 ssh 客户端（见
  [rust/examples/ssh_client.rs](rust/examples/ssh_client.rs)）

### 文档

- [rust/README.md](rust/README.md) —— 构建、库 API、环境变量、测试
- [RUST_PORT_PLAN.md](RUST_PORT_PLAN.md) —— 设计决策、协议对齐说明、已知偏差

### 许可证

MIT
