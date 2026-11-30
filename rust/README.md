# trzsz (Rust)

A Rust port of [trzsz-go](https://github.com/trzsz/trzsz-go): `trz`, `tsz` and
the `trzsz` wrapper. Wire compatible with the Go implementation — the same
`::TRZSZ:TRANSFER:` handshake, the same protocol versions 2/3/4, the same
escapes — so a Rust client talks to a Go server and the other way round.

## Build

```bash
cd rust
cargo build --release
# target/release/{trz,tsz,trzsz}
```

Requires Rust 1.85+ (edition 2024).

## Install

Copy the three binaries into a directory on `PATH` on both the local machine
and the remote host. The `trzsz` wrapper only needs to exist locally; `trz` and
`tsz` must be reachable from the remote shell.

## Usage

Identical to the Go version:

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
| Protocol core (transfer / pipeline / resume / archive / tunnel) | done, Go interop tested |
| `trz` / `tsz` CLI, directory transfer, resume, tunnel, fork | done |
| `trzsz` wrapper: pty, trigger detection, progress bar, OSC52 | done |
| Pause / resume and the Ctrl-C stop prompt | done |
| Trace log (`-t`, in-band `<ENABLE_TRZSZ_TRACE_LOG>`) | done |
| Drag & drop upload (`-d`), incl. the `cygpath` fallback | done |
| `-z` zmodem pump (needs lrzsz installed) | ported, handshake verified |
| tmux normal mode / `tmux -CC` framing | ported, unit tested; a live `tmux -CC` session is the remaining check |
| Relay (`-r`) with standby reset and tunnel | ported, tunnel tested over loopback |

Known differences from the Go implementation are listed in
`../RUST_PORT_PLAN.md` §9.

## Library use

`TrzszFilter` is the embeddable object (Go's `trzsz.TrzszFilter`):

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

## Tests

```bash
cargo test --all-targets          # unit + integration
cargo clippy --all-targets
cargo fmt --check
```

Interop against the Go binaries runs automatically when they are available:

```bash
TRZSZ_GO_TRZ=/path/to/go/trz TRZSZ_GO_TSZ=/path/to/go/tsz cargo test
```

`TRZSZ_ZMODEM_SZ` / `TRZSZ_ZMODEM_RZ` point at the lrzsz binaries for the `-z`
path, `TRZSZ_CYGPATH` at the Cygwin `cygpath` helper.
