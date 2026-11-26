//! Protocol foundation ported from the Go package `trzsz`.
//!
//! Each module names the Go source file it mirrors; wire-visible behaviour
//! (message text, byte layouts, timeouts) must not diverge from it.

pub mod buffer;
pub mod encoding;
pub mod error;
pub mod escape;
pub mod version;

pub use buffer::{TimeoutHandle, TrzszBuffer};
pub use encoding::{decode_string, encode_bytes, encode_string, write_all};
pub use error::TrzszError;
pub use escape::{
    ESCAPE_LEADER_BYTE, EscapeTable, escape_chars_to_table, escape_data, get_escape_chars,
    unescape_data,
};
pub use version::TrzszVersion;
