//! Protocol foundation ported from the Go package `trzsz`.
//!
//! Each module names the Go source file it mirrors; wire-visible behaviour
//! (message text, byte layouts, timeouts) must not diverge from it.

pub mod append;
pub mod archive;
pub mod buffer;
pub mod control;
pub mod encoding;
pub mod error;
pub mod escape;
pub mod pipeline;
pub mod source_file;
pub mod transfer;
pub mod version;

pub use append::{PrefixHash, PrefixHashAck};
pub use archive::{ArchiveReader, RecvTarget, SendSource, archive_source_files};
pub use buffer::{TimeoutHandle, TrzszBuffer};
pub use control::{StopChoice, TransferControl};
pub use encoding::{decode_string, encode_bytes, encode_string, write_all};
pub use error::TrzszError;
pub use escape::{
    ESCAPE_LEADER_BYTE, EscapeTable, escape_chars_to_table, escape_data, get_escape_chars,
    unescape_data,
};
pub use source_file::{SourceFile, TargetFile, check_paths_readable, format_saved_files};
pub use transfer::{
    PROTOCOL_VERSION, PROTOCOL_VERSION2, PROTOCOL_VERSION3, PROTOCOL_VERSION4, Progress, Transfer,
    TransferAction, TransferConfig, affected_by_windows, set_affected_by_windows,
};
pub use version::TrzszVersion;
