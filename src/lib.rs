//! trzsz — a Rust port of trzsz-go.

pub mod app;
pub mod chooser;
pub mod cli;
pub mod config;
pub mod console;
pub mod drag;
pub mod filter;
pub mod fork;
pub mod osc52;
pub mod progress;
pub mod proto;
pub mod pty;
pub mod relay;
pub mod tmux;
pub mod tmuxcc;
pub mod tracelog;
pub mod version;
pub mod wrapper;
pub mod zmodem;
pub mod zmodem_pump;

pub use app::{trz_main, tsz_main};
pub use cli::{BaseArgs, BufSize, Compress, TrzArgs, TrzszArgs, TszArgs};
pub use fork::fork_to_background;
pub use proto::{TrzszBuffer, TrzszError, TrzszVersion};
pub use version::{VERSION, version_line};
pub use wrapper::trzsz_main;

/// The process exit code for an internal `i32` result.
///
/// Negative codes become `1`: the binaries return an `ExitCode` instead of
/// calling `std::process::exit`, so the terminal guards (`Drop`) always run, and
/// a dropped guard must never turn a failure into success.
pub fn exit_code(code: i32) -> std::process::ExitCode {
    let code = u8::try_from(code).unwrap_or(1);
    std::process::ExitCode::from(code)
}
