//! trzsz — a Rust port of trzsz-go.

pub mod cli;
pub mod version;

pub use cli::{BaseArgs, BufSize, Compress, TrzArgs, TrzszArgs, TszArgs};
pub use version::{VERSION, version_line};
