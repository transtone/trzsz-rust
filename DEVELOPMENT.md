# trzsz (Rust)

A standalone Rust implementation of `trz` / `tsz` and the `trzsz` wrapper. It
uses the same wire protocol as the other trzsz implementations — the same
`::TRZSZ:TRANSFER:` handshake, protocol versions 2/3/4 and escapes — so it can
be mixed with them on either end. Nothing here needs a Go toolchain.

## Build

```bash
cargo build --release
# target/release/{trz,tsz,trzsz}
```

Requires Rust 1.85+ (edition 2024).

## Install

Copy the three binaries into a directory on `PATH` on both the local machine
and the remote host. The `trzsz` wrapper only needs to exist locally; `trz` and
`tsz` must be reachable from the remote shell.

## Usage

Same CLI surface as the other trzsz implementations:

```bash
# local: wrap the ssh session
trzsz ssh user@host        # or: trzsz -r ssh user@host  (relay through a jump host)

# remote: send / receive
tsz file.txt dir/          # download to the local machine
trz                        # upload
```

Options: `trzsz [-h] [-v] [-r] [-t] [-d] [-z] [-o] command line`, plus `trz` /
`tsz` flags (`-b`, `-e`, `-d`, `-y`, `-o`, `-f`, `-q`, `-t`, `--timeout`,
`--bufsize`, `--compress`, `--escape`).

## What is implemented

| Area | Status |
|---|---|
| Protocol core (transfer / pipeline / resume / archive / tunnel) | done, CLI-level end-to-end tested |
| `trz` / `tsz` CLI, directory transfer, resume, tunnel, fork | done |
| `trzsz` wrapper: pty, trigger detection, progress bar, OSC52 | done; pty end-to-end covered by `tests/wrapper_e2e.rs` on Windows and Linux/macOS CI |
| Windows ConPTY backend | `conpty` (same design as Go's `UserExistsError/conpty`); exit codes, resize and shutdown tested |
| Pause / resume and the Ctrl-C stop prompt | done |
| Trace log (`-t`, in-band `<ENABLE_TRZSZ_TRACE_LOG>`) | done |
| Drag & drop upload (`-d`), incl. the `cygpath` fallback | done |
| `-z` zmodem pump (needs lrzsz installed) | ported, handshake verified |
| tmux normal mode / `tmux -CC` framing | ported, unit tested; a live `tmux -CC` session is the remaining check |
| Relay (`-r`) with standby reset and tunnel | ported, tunnel tested over loopback |

Protocol notes and known deviations are listed in `RUST_PORT_PLAN.md` §9.

## Library use

`TrzszFilter` is the embeddable object:

```rust
use trzsz::filter::{FilterOptions, TrzszFilter};

let mut filter = TrzszFilter::new(
    Box::new(std::io::stdin()),
    Box::new(std::io::stdout()),
    Box::new(ssh_stdin),   // to the server
    Box::new(ssh_stdout),  // from the server
    FilterOptions { terminal_columns: 120, enable_osc52: true, ..Default::default() },
);
filter.set_default_upload_path("/home/me/uploads");
filter.run()?;
```

See `examples/ssh_client.rs` for a full client (it drives the system `ssh`
binary in a pty, so no ssh crate is needed).

## Release

Push a tag and GitHub Actions packages every platform and attaches the archives
to the release:

```bash
git tag v1.2.0
git push origin v1.2.0
```

`.github/workflows/rust-release.yml` builds and uploads (one archive per target):

| Platform | Targets |
|---|---|
| Linux | `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` (musl = static) |
| macOS | `x86_64-apple-darwin`, `aarch64-apple-darwin` |
| Windows | `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`, `i686-pc-windows-msvc` |
| FreeBSD | `x86_64-unknown-freebsd` |

Each archive (`trzsz-<tag>-<target>.tar.gz` / `.zip`) contains `trz`, `tsz`,
`trzsz`, `LICENSE`, `README.md`, `README.cn.md` and `DEVELOPMENT.md`; the
workflow runs `--version` on the packaged binaries before uploading, and warns
when the tag does not match the version in `Cargo.toml`.
Cross builds (aarch64, musl, FreeBSD) go through `cross`, so they run on
`ubuntu-latest` with Docker.

## Limitations

- **zellij**: a zellij pane parses every byte the program writes through its own
  VT emulator and re-renders it (`zellij-server/src/panes/terminal_pane.rs`), so
  the terminal stream is not byte-transparent. Transfers still work because the
  data travels over the tunnel and only the short `ACT` / `CFG` lines cross the
  pane — confirmed on a real zellij session with v1.2.5. With the tunnel off
  (`TRZSZ_TUNNEL=0`) or a client that cannot dial it, the transfer stalls, and
  `trz` / `tsz` print a warning when `ZELLIJ` is set.
  tmux needs no tunnel: trzsz bypasses it (writes to the tmux client's tty, or
  uses `-CC` control mode).
- **tunnel**: on by default (the peer only uses it when it can dial through the
  session, as tssh does; others ignore the advertised port). Set
  `TRZSZ_TUNNEL=0` to disable. Verified against the Go client library both ways
  at 200 KB and 2 MB (`tests/tunnel.rs`, `tools/gointerop/`).

## Tests

```bash
cargo test --all-targets          # unit + integration
cargo clippy --all-targets
cargo fmt --check
```

The integration tests spawn the freshly built `trz` / `tsz` as the server, so
the suite is self-contained (no external implementation, no network).

`TRZSZ_ZMODEM_SZ` / `TRZSZ_ZMODEM_RZ` point at the lrzsz binaries for the `-z`
path, `TRZSZ_CYGPATH` at the Cygwin `cygpath` helper.
