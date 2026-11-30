## trzsz (Rust) – Native trzsz Support for Local Shell Terminals

[![MIT License](https://img.shields.io/badge/license-MIT-green.svg?style=flat)](https://choosealicense.com/licenses/mit/)

A Rust implementation of `trzsz`: `trz` / `tsz` for the remote side and the
`trzsz` wrapper for the local side. It talks the same wire protocol as the other
trzsz implementations (protocol versions 2 / 3 / 4), so a Rust client works with
any conforming server and vice versa.

_Please check [https://trzsz.github.io](https://trzsz.github.io) for what
`trzsz ( trz / tsz )` is and how it feels to use._

### Installation

Build from source (Rust 1.85+):

```sh
cd rust
cargo build --release
# rust/target/release/{trz,tsz,trzsz}
```

Prebuilt release archives for Linux (glibc / musl), macOS, Windows and FreeBSD
are produced by `.github/workflows/rust-release.yml`.

Put `trzsz` on the local machine's `PATH`, and `trz` + `tsz` on the remote
machine's `PATH`.

### Usage

```sh
# local: wrap the ssh session
trzsz ssh user@host

# local, through a jump host that runs trzsz itself
trzsz -r ssh user@host

# remote
tsz file.txt dir/    # download to the local machine
trz                  # upload
```

Wrapper options: `trzsz [-h] [-v] [-r] [-t] [-d] [-z] [-o] command line`
(`-t` trace log, `-d` drag & drop upload, `-z` zmodem lrzsz, `-o` OSC52
clipboard, `-r` relay).

### Features

- Single file, directory (archive), resume (prefix hash) and tunnel transfers
- Pause / resume and a Ctrl-C confirmation while transferring
- Progress bar, OSC52 clipboard, drag & drop uploads
- `tmux` normal mode and `tmux -CC` (control mode) support
- Embeddable `TrzszFilter` for your own ssh client (see
  [rust/examples/ssh_client.rs](rust/examples/ssh_client.rs))

### Documents

- [rust/README.md](rust/README.md) – build, API, environment variables, tests
- [RUST_PORT_PLAN.md](RUST_PORT_PLAN.md) – design decisions, protocol parity
  notes and known deviations

### License

MIT
