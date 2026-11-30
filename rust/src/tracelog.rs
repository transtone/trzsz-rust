//! Port of Go `traceLogger` (`comm.go`): `--tracelog` arms the detector, and the
//! log itself is switched on / off by `<ENABLE_TRZSZ_TRACE_LOG>` /
//! `<DISABLE_TRZSZ_TRACE_LOG>` appearing in the server output stream.
//!
//! Every logged chunk becomes one line `[typ]<zlib+base64>`, exactly like Go's
//! `encodeBytes`.

use std::borrow::Cow;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

pub const ENABLE_TOKEN: &str = "<ENABLE_TRZSZ_TRACE_LOG>";
pub const DISABLE_TOKEN: &str = "<DISABLE_TRZSZ_TRACE_LOG>";

/// Go keeps appending until the process ends; cap it so a long session cannot
/// fill the disk.
const MAX_TRACE_LOG_BYTES: u64 = 16 * 1024 * 1024;

/// Port of Go `encodeBytes`: zlib compress, then base64.
pub fn encode_bytes(buf: &[u8]) -> String {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    let _ = encoder.write_all(buf);
    match encoder.finish() {
        Ok(compressed) => STANDARD.encode(compressed),
        Err(_) => String::new(),
    }
}

struct TraceState {
    file: std::fs::File,
    path: PathBuf,
    written: u64,
    capped: bool,
}

/// Port of Go `traceLogger`.
pub struct TraceLogger {
    armed: AtomicBool,
    state: Mutex<Option<TraceState>>,
}

impl Default for TraceLogger {
    fn default() -> Self {
        Self::new()
    }
}

impl TraceLogger {
    pub const fn new() -> Self {
        Self {
            armed: AtomicBool::new(false),
            state: Mutex::new(None),
        }
    }

    /// Go's `options.DetectTraceLog` (`-t` / `--tracelog`).
    pub fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::SeqCst)
    }

    /// Path of the log currently being written, if any.
    pub fn current_path(&self) -> Option<PathBuf> {
        let state = self.state.lock().ok()?;
        state.as_ref().map(|state| state.path.clone())
    }

    /// Port of Go `writeTraceLog`: returns the buffer, with the toggle token
    /// replaced by a human readable message when the state changed.
    pub fn write_trace_log<'a>(&self, buf: &'a [u8], typ: &str) -> Cow<'a, [u8]> {
        if !self.is_armed() {
            return Cow::Borrowed(buf);
        }
        let Ok(mut guard) = self.state.lock() else {
            return Cow::Borrowed(buf);
        };

        if guard.is_some() && typ == "svrout" && contains(buf, DISABLE_TOKEN.as_bytes()) {
            let path = guard
                .as_ref()
                .map(|state| state.file_path())
                .unwrap_or_default();
            if let Some(mut state) = guard.take() {
                let _ = state.file.flush();
            }
            let msg = format!("Closed trace log at {path}");
            return Cow::Owned(replace_all(buf, DISABLE_TOKEN.as_bytes(), msg.as_bytes()));
        }

        if guard.is_none() && typ == "svrout" && contains(buf, ENABLE_TOKEN.as_bytes()) {
            let (msg, state) = match open_trace_log() {
                Ok(state) => {
                    let msg = format!("Writing trace log to {}", state.file_path());
                    (msg, Some(state))
                }
                Err(err) => (format!("Create log file error: {err}"), None),
            };
            *guard = state;
            return Cow::Owned(replace_all(buf, ENABLE_TOKEN.as_bytes(), msg.as_bytes()));
        }

        if let Some(state) = guard.as_mut() {
            state.append(typ, buf);
        }
        Cow::Borrowed(buf)
    }
}

impl TraceState {
    fn file_path(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    fn append(&mut self, typ: &str, buf: &[u8]) {
        if self.capped {
            return;
        }
        let line = format!("[{typ}]{}\n", encode_bytes(buf));
        if self.written + line.len() as u64 > MAX_TRACE_LOG_BYTES {
            self.capped = true;
            let note = format!("Trace log reached {MAX_TRACE_LOG_BYTES} bytes, stopped writing.\n");
            let _ = self.file.write_all(note.as_bytes());
            let _ = self.file.flush();
            return;
        }
        if self.file.write_all(line.as_bytes()).is_ok() {
            self.written += line.len() as u64;
        }
    }
}

fn open_trace_log() -> std::io::Result<TraceState> {
    let dir = std::env::temp_dir();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = dir.join(format!("trzsz_{}_{stamp}.log", std::process::id()));
    let file = std::fs::File::create(&path)?;
    Ok(TraceState {
        file,
        written: 0,
        capped: false,
        path,
    })
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn replace_all(haystack: &[u8], needle: &[u8], with: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(haystack.len());
    let mut i = 0;
    while i < haystack.len() {
        if haystack[i..].starts_with(needle) {
            out.extend_from_slice(with);
            i += needle.len();
        } else {
            out.push(haystack[i]);
            i += 1;
        }
    }
    out
}

/// Process wide logger, the Rust stand-in for Go's per-filter `logger` field.
pub fn global() -> &'static TraceLogger {
    static GLOBAL: TraceLogger = TraceLogger::new();
    &GLOBAL
}

/// Go `t.writeTraceLog`: log unless the transfer is tunneled (`ignout`).
pub fn write_log<'a>(buf: &'a [u8], typ: &str) -> Cow<'a, [u8]> {
    global().write_trace_log(buf, typ)
}

/// Convenience for tests / callers that need the file path.
pub fn current_log_path() -> Option<PathBuf> {
    global().current_path()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_logger_passes_the_buffer_through() {
        let logger = TraceLogger::new();
        let buf = b"hello";
        assert_eq!(logger.write_trace_log(buf, "tosvr").as_ref(), buf);
        assert!(logger.current_path().is_none());
    }

    #[test]
    fn enable_token_creates_the_log_and_is_replaced() {
        let logger = TraceLogger::new();
        logger.arm();
        let out = logger.write_trace_log(ENABLE_TOKEN.as_bytes(), "svrout");
        let text = String::from_utf8_lossy(&out).into_owned();
        assert!(text.starts_with("Writing trace log to "), "{text}");
        let path = logger.current_path().expect("log path");

        logger.write_trace_log(b"abc", "tosvr");
        logger.write_trace_log(b"def", "rcvbuf");
        let content = std::fs::read_to_string(&path).expect("log file");
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2, "{content}");
        assert!(lines[0].starts_with("[tosvr]"));
        assert!(lines[1].starts_with("[rcvbuf]"));

        let out = logger.write_trace_log(DISABLE_TOKEN.as_bytes(), "svrout");
        assert!(String::from_utf8_lossy(&out).starts_with("Closed trace log at "));
        assert!(logger.current_path().is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn log_size_is_capped() {
        let logger = TraceLogger::new();
        logger.arm();
        let _ = logger.write_trace_log(ENABLE_TOKEN.as_bytes(), "svrout");
        let path = logger.current_path().expect("log path");
        // Incompressible payloads, otherwise zlib shrinks each chunk to nothing.
        let mut chunk = vec![0u8; 8 * 1024];
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        for byte in chunk.iter_mut() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = (state >> 24) as u8;
        }
        for _ in 0..(MAX_TRACE_LOG_BYTES / 8 / 1024 + 8) {
            logger.write_trace_log(&chunk, "tosvr");
        }
        let content = std::fs::read_to_string(&path).expect("log file");
        assert!(content.contains("stopped writing"), "cap not applied");
        assert!(content.len() as u64 <= MAX_TRACE_LOG_BYTES + 4096);
        let _ = std::fs::remove_file(&path);
    }
}
