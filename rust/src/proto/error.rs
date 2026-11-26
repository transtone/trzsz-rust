//! 1:1 port of `trzsz/comm.go` `trzszError` (lines 216-275).
//!
//! Message text is wire-visible: peers display it, and callers branch on the
//! error type, so both strings and predicates must stay identical to Go.

use std::fmt;

use super::encoding::decode_string;

/// Mirror of Go's `trzszError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrzszError {
    message: String,
    err_type: String,
    trace: bool,
}

/// Message of Go's `errStopped`.
pub const STOPPED_MESSAGE: &str = "Stopped";
/// Message of Go's `errStoppedAndDeleted`.
pub const STOPPED_AND_DELETED_MESSAGE: &str = "Stopped and deleted";
/// Message of Go's `errReceiveDataTimeout`.
pub const RECEIVE_DATA_TIMEOUT_MESSAGE: &str = "Receive data timeout";

impl TrzszError {
    /// Port of Go `newTrzszError`.
    pub fn new(message: impl Into<String>, err_type: impl Into<String>, trace: bool) -> Self {
        let mut message = message.into();
        let err_type = err_type.into();
        if err_type == "fail" || err_type == "FAIL" || err_type == "EXIT" {
            match decode_string(&message) {
                Ok(decoded) => message = String::from_utf8_lossy(&decoded).into_owned(),
                Err(e) => message = format!("decode [{message}] error: {e}"),
            }
        } else if !err_type.is_empty() {
            message = format!("[TrzszError] {err_type}: {message}");
        }
        let err = Self {
            message,
            err_type,
            trace,
        };
        // Go appends debug.Stack() when the error is traceable. A Rust backtrace
        // is captured lazily and may be disabled at runtime, so it would alter the
        // message text. Only append one when the caller explicitly asked for it
        // and a backtrace is actually available.
        if err.is_trace_back() {
            let backtrace = std::backtrace::Backtrace::capture();
            if backtrace.status() == std::backtrace::BacktraceStatus::Captured {
                let mut message = err.message.clone();
                message.push('\n');
                message.push_str(&backtrace.to_string());
                return Self { message, ..err };
            }
        }
        err
    }

    /// Port of Go `simpleTrzszError`.
    pub fn simple(message: impl Into<String>) -> Self {
        Self::new(message, "", false)
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn err_type(&self) -> &str {
        &self.err_type
    }

    /// Port of Go `isTraceBack`.
    pub fn is_trace_back(&self) -> bool {
        if self.err_type == "fail" || self.err_type == "EXIT" {
            return false;
        }
        self.trace
    }

    /// Port of Go `isRemoteExit`.
    pub fn is_remote_exit(&self) -> bool {
        self.err_type == "EXIT"
    }

    /// Port of Go `isRemoteFail`.
    pub fn is_remote_fail(&self) -> bool {
        self.err_type == "fail" || self.err_type == "FAIL"
    }

    /// Port of Go `isStopAndDelete`.
    pub fn is_stop_and_delete(&self) -> bool {
        self.err_type == "fail" && self.message == STOPPED_AND_DELETED_MESSAGE
    }

    /// Go's `errStopped`.
    pub fn stopped() -> Self {
        Self::simple(STOPPED_MESSAGE)
    }

    /// Go's `errStoppedAndDeleted`.
    pub fn stopped_and_deleted() -> Self {
        Self::simple(STOPPED_AND_DELETED_MESSAGE)
    }

    /// Go's `errReceiveDataTimeout`.
    pub fn receive_data_timeout() -> Self {
        Self::simple(RECEIVE_DATA_TIMEOUT_MESSAGE)
    }
}

impl fmt::Display for TrzszError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TrzszError {}

impl From<std::io::Error> for TrzszError {
    fn from(e: std::io::Error) -> Self {
        Self::simple(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::encoding::encode_string;

    #[test]
    fn display_is_message() {
        let e = TrzszError::simple("Receive data timeout");
        assert_eq!(e.to_string(), "Receive data timeout");
        assert_eq!(e.err_type(), "");
        assert!(!e.is_trace_back());
    }

    #[test]
    fn prefixes_err_type() {
        let e = TrzszError::new("boom", "colon", false);
        assert_eq!(e.to_string(), "[TrzszError] colon: boom");
        assert!(!e.is_remote_exit());
        assert!(!e.is_remote_fail());
        assert_eq!(e.err_type(), "colon");
    }

    #[test]
    fn decodes_fail_and_exit_payloads() {
        let payload = encode_string("Cancelled");
        let e = TrzszError::new(payload.clone(), "fail", false);
        assert_eq!(e.to_string(), "Cancelled");
        assert!(e.is_remote_fail());

        let e = TrzszError::new(payload, "EXIT", false);
        assert_eq!(e.to_string(), "Cancelled");
        assert!(e.is_remote_exit());
        assert!(!e.is_trace_back());
    }

    #[test]
    fn invalid_payload_reports_decode_error() {
        let e = TrzszError::new("not-base64!!", "FAIL", false);
        assert!(e.to_string().starts_with("decode [not-base64!!] error: "));
    }

    #[test]
    fn stop_and_delete_matches_go() {
        let e = TrzszError::simple(STOPPED_AND_DELETED_MESSAGE);
        assert!(!e.is_stop_and_delete(), "Go requires err_type == fail");

        // A remote fail arrives encoded and is decoded by `new`.
        let e = TrzszError::new(encode_string(STOPPED_AND_DELETED_MESSAGE), "fail", false);
        assert_eq!(e.to_string(), STOPPED_AND_DELETED_MESSAGE);
        assert!(e.is_stop_and_delete());
    }
}
