# gointerop — 和 Go 版 trzsz 真机对拍

`tests/` 里的用例都是本仓自己对自己。这个 harness 换一种做法：**用 Go 的
trzsz 客户端库**（`github.com/trzsz/trzsz-go`，也就是 tssh 内嵌的那个）去驱动我们的
`trz` / `tsz` 二进制，走纯管道、不需要 ssh。

它抓出过两个真 bug：服务端把进度条画进协议流、隧道开起来后卡死。

## 依赖

- Go 1.26+（`trzsz-go` 的 `go.mod` 要求）
- 模块代理可达：`export GOPROXY=https://goproxy.io,direct`（或你自己的镜像）

## 构建

```bash
cd tools/gointerop
go build -o harness.exe .        # Linux/macOS: -o harness
```

## 用法

```bash
# 上传：Go 客户端 → Rust trz（工作目录即落盘位置）
TRZSZ_AFFECTED_BY_WINDOWS=0 ../../target/release/trz   # 由 harness 拉起，无需手工
./harness -server ../../target/release/trz -cwd /tmp/dst -upload /path/file.bin

# 下载：Rust tsz → Go 客户端
SERVER_ARGS=/path/file.bin ./harness -server ../../target/release/tsz -download /tmp/dst

# 带隧道（客户端装 connector，tssh 就是这么做的）
./harness -server ../../target/release/trz -cwd /tmp/dst -upload /path/file.bin -tunnel

# 抓协议字节（服务端输出 / 客户端发出的字节）
./harness ... -raw /tmp/raw.bin     # 生成 /tmp/raw.bin 与 /tmp/raw.bin.client
```

`SERVER_ARGS` 是透传给服务端二进制的额外参数（空格分隔）。

Windows 上有现成脚本：`tun_test.ps1 -Mode up|down -Connector -Size 2000003`。

## 注意

- harness 通过 `io.Pipe` 控制触发顺序：`OneTimeUpload` 排在服务端输出泵之前，
  否则 Go 客户端看到触发串时会去弹选择框（无 GUI 环境会卡住）。
- 服务端建议设 `TRZSZ_AFFECTED_BY_WINDOWS=0`，模拟真实部署（Linux 服务器）；
  不设则走 Windows 方言（`!\n`），双方方言必须一致。
