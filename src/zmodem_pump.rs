//! The `-z` / `--zmodem` pump: Go `zmodem.go`'s `handleServerOutput`,
//! `handleZmodemStream`, `ensureOverAndOut`, `ensureClientExit` and the stderr
//! parsing, over abstract streams so it can be driven without lrzsz installed.
//!
//! Go owns an `exec.Cmd` directly; here [`spawn`] yields the same pipes and the
//! pump only sees `Read` / `Write`, which is also what the tests use.

use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::proto::error::TrzszError;
use crate::zmodem::{CANCEL_FULL_SEQUENCE, CANCEL_SUB_SEQUENCE, CANNOT_OPEN_FILE, OVER_AND_OUT};

/// Messages Go writes to the client: `Success!!` in green.
pub const SUCCESS_MESSAGE: &str = "\x1b[1;32mSuccess!!\x1b[0m";

/// Go's `zmodemFinishRegexp`: `\*\*\x18B0[01]` (a `(con|un)finished` marker).
const FINISH_TAG: &[u8] = b"**\x18B0";

/// Port of Go `isUnfinished`: `OO` right after the finish marker means the peer
/// still has data queued, so the transfer is not over yet.
fn is_over_and_out(buf: &[u8]) -> bool {
    contains(buf, b"OO\x08\x08")
}

/// Go's `zmodemFinishRegexp.Match`: the short `**\x18B0[01]` frames only.
pub fn is_finish_frame(buf: &[u8]) -> bool {
    buf.len() < 50 && contains(buf, FINISH_TAG) && !is_over_and_out(buf)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Which side of the transfer the local client is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Upload,
    Download,
}

/// Port of Go `zmodemTransfer`'s state machine (without the progress bar).
pub struct ZmodemSession {
    /// Local client's stdin (to `sz` / `rz`).
    child_in: Arc<Mutex<Box<dyn Write + Send>>>,
    /// Server side (the pty).
    server_in: Arc<Mutex<Box<dyn Write + Send>>>,
    /// Where user facing messages go (the client's stdout).
    client_out: Arc<Mutex<Box<dyn Write + Send>>>,
    direction: Direction,
    stopped: AtomicBool,
    cleaned: AtomicBool,
    error_occurred: AtomicBool,
    server_finished: AtomicBool,
    client_finished: AtomicBool,
    recv_files: Mutex<Vec<String>>,
    send_files: Mutex<Vec<String>>,
    skip_files: Mutex<Vec<String>>,
}

impl ZmodemSession {
    pub fn new(
        child_in: Box<dyn Write + Send>,
        server_in: Box<dyn Write + Send>,
        client_out: Box<dyn Write + Send>,
        direction: Direction,
    ) -> Self {
        Self {
            child_in: Arc::new(Mutex::new(child_in)),
            server_in: Arc::new(Mutex::new(server_in)),
            client_out: Arc::new(Mutex::new(client_out)),
            direction,
            stopped: AtomicBool::new(false),
            cleaned: AtomicBool::new(false),
            error_occurred: AtomicBool::new(false),
            server_finished: AtomicBool::new(false),
            client_finished: AtomicBool::new(false),
            recv_files: Mutex::new(Vec::new()),
            send_files: Mutex::new(Vec::new()),
            skip_files: Mutex::new(Vec::new()),
        }
    }

    /// Shared handles so the filter can feed server output from its own thread
    /// while the pump runs.
    pub fn handles(&self) -> ZmodemHandles {
        ZmodemHandles {
            child_in: Arc::clone(&self.child_in),
            server_in: Arc::clone(&self.server_in),
        }
    }

    /// Port of Go `isTransferringFiles`.
    pub fn is_transferring_files(&self) -> bool {
        !self.stopped.load(Ordering::SeqCst) || !self.cleaned.load(Ordering::SeqCst)
    }

    fn write_message(&self, msg: &str) {
        if let Ok(mut out) = self.client_out.lock() {
            let _ = out.write_all(msg.as_bytes());
            let _ = out.flush();
        }
    }

    fn write_child(&self, buf: &[u8]) -> std::io::Result<()> {
        let mut child = self.child_in.lock().expect("zmodem child lock");
        child.write_all(buf)?;
        child.flush()
    }

    fn write_server(&self, buf: &[u8]) {
        if let Ok(mut server) = self.server_in.lock() {
            let _ = server.write_all(buf);
            let _ = server.flush();
        }
    }

    /// Port of Go `handleZmodemError`.
    pub fn handle_error(&self, msg: &str) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        self.error_occurred.store(true, Ordering::SeqCst);
        let _ = crate::tracelog::write_log(msg.as_bytes(), "debug");
        self.write_server(CANCEL_FULL_SEQUENCE);
        let _ = self.write_child(CANCEL_FULL_SEQUENCE);
        self.write_message(msg);
    }

    /// Port of Go `stopTransferringFiles`.
    pub fn stop_transferring_files(&self) {
        self.handle_error("Stopped");
    }

    /// Port of Go `handleServerOutput`: `true` means "swallowed".
    pub fn handle_server_output(&self, buf: &[u8]) -> bool {
        if self.stopped.load(Ordering::SeqCst) {
            return !self.cleaned.load(Ordering::SeqCst);
        }

        if is_finish_frame(buf) && !self.server_finished.swap(true, Ordering::SeqCst) {
            self.ensure_over_and_out();
        }
        // Forward the remote side into the local client.
        if self.write_child(buf).is_err() {
            self.handle_error("write to client failed");
            return true;
        }
        true
    }

    /// Port of Go `handleZmodemStream`: forward the local client's output to the
    /// server until the client closes stdout.
    pub fn pump_client_output<R: Read>(&self, mut client_out: R) {
        let mut buf = [0u8; 32 * 1024];
        loop {
            let n = match client_out.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let chunk = &buf[..n];
            let _ = crate::tracelog::write_log(chunk, "zmodem");
            if self.error_occurred.load(Ordering::SeqCst) {
                break;
            }
            if is_finish_frame(chunk) && !self.client_finished.swap(true, Ordering::SeqCst) {
                self.ensure_over_and_out();
            }
            if let Ok(mut server) = self.server_in.lock() {
                if server.write_all(chunk).is_err() {
                    drop(server);
                    self.handle_error("write to server failed");
                    break;
                }
                let _ = server.flush();
            }
        }
        self.finish();
    }

    /// Port of Go `ensureOverAndOut`: only when both sides said finished.
    pub fn ensure_over_and_out(&self) {
        if !self.server_finished.load(Ordering::SeqCst)
            || !self.client_finished.load(Ordering::SeqCst)
        {
            return;
        }
        match self.direction {
            Direction::Upload => self.write_server(OVER_AND_OUT),
            Direction::Download => {
                let _ = self.write_child(OVER_AND_OUT);
            }
        }
    }

    /// Port of the tail of Go `checkClientExited`: report and clean up.
    pub fn finish(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.cleaned.store(true, Ordering::SeqCst);
        let _ = crate::tracelog::write_log(b"zmodem end", "debug");

        if !self.error_occurred.load(Ordering::SeqCst) {
            self.write_message(SUCCESS_MESSAGE);
            let recv = self
                .recv_files
                .lock()
                .map(|f| f.clone())
                .unwrap_or_default();
            let send = self
                .send_files
                .lock()
                .map(|f| f.clone())
                .unwrap_or_default();
            let skip = self
                .skip_files
                .lock()
                .map(|f| f.clone())
                .unwrap_or_default();
            if !recv.is_empty() {
                self.write_message(&format!("\r\nSaved files: {}\r\n", recv.join(", ")));
            } else if !send.is_empty() {
                let transferred: Vec<&String> =
                    send.iter().filter(|name| !skip.contains(name)).collect();
                if !transferred.is_empty() {
                    let names: Vec<String> = transferred.into_iter().cloned().collect();
                    self.write_message(&format!("\r\nTransferred files: {}\r\n", names.join(", ")));
                }
            }
            if !skip.is_empty() {
                self.write_message(&format!("\r\nSkipped files: {}\r\n", skip.join(", ")));
            }
        }

        // Make sure the server exits.
        self.write_server(CANCEL_FULL_SEQUENCE);
    }

    /// Port of Go `handleZmodemStderr`: `Receiving` / `Sending` / `skipped`
    /// lines. Also swallows the remote cancel message.
    pub fn handle_stderr_line(&self, line: &str) {
        if let Some(name) = crate::zmodem::receiving_file(line.as_bytes()) {
            self.recv_files.lock().unwrap().push(name);
            return;
        }
        if let Some(name) = crate::zmodem::sending_file(line.as_bytes()) {
            self.send_files.lock().unwrap().push(name);
            return;
        }
        if let Some(name) = crate::zmodem::skipped_file(line.as_bytes()) {
            self.skip_files.lock().unwrap().push(name);
        }
    }

    pub fn recv_files(&self) -> Vec<String> {
        self.recv_files
            .lock()
            .map(|f| f.clone())
            .unwrap_or_default()
    }

    pub fn send_files(&self) -> Vec<String> {
        self.send_files
            .lock()
            .map(|f| f.clone())
            .unwrap_or_default()
    }

    pub fn skip_files(&self) -> Vec<String> {
        self.skip_files
            .lock()
            .map(|f| f.clone())
            .unwrap_or_default()
    }

    /// Port of the "server canceled before the client startup" branch: the
    /// session is over before it began.
    pub fn server_cancelled(buf: &[u8]) -> bool {
        contains(buf, CANCEL_SUB_SEQUENCE) || contains(buf, CANNOT_OPEN_FILE)
    }
}

/// Handles shared with the filter's output pump.
pub struct ZmodemHandles {
    child_in: Arc<Mutex<Box<dyn Write + Send>>>,
    server_in: Arc<Mutex<Box<dyn Write + Send>>>,
}

impl ZmodemHandles {
    pub fn write_to_child(&self, buf: &[u8]) -> Result<(), TrzszError> {
        let mut child = self.child_in.lock().expect("zmodem child lock");
        child
            .write_all(buf)
            .map_err(|e| TrzszError::simple(format!("write to client failed: {e}")))
    }

    pub fn write_to_server(&self, buf: &[u8]) {
        if let Ok(mut server) = self.server_in.lock() {
            let _ = server.write_all(buf);
            let _ = server.flush();
        }
    }
}

/// Wait for the client to exit, the way Go's `ensureClientExit` guarantees
/// progress even when the child ignores stdin closing.
pub fn ensure_client_exit(child: &mut std::process::Child) {
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::{Receiver, Sender};

    struct ChanWriter(Sender<Vec<u8>>);

    impl Write for ChanWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .send(buf.to_vec())
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn new_session(direction: Direction) -> (ZmodemSession, Receiver<Vec<u8>>, Receiver<Vec<u8>>) {
        let (child_tx, child_rx) = crossbeam_channel::unbounded();
        let (server_tx, server_rx) = crossbeam_channel::unbounded();
        let session = ZmodemSession::new(
            Box::new(ChanWriter(child_tx)),
            Box::new(ChanWriter(server_tx)),
            Box::new(std::io::sink()),
            direction,
        );
        (session, child_rx, server_rx)
    }

    fn drain(rx: &Receiver<Vec<u8>>) -> Vec<u8> {
        let mut out = Vec::new();
        while let Ok(chunk) = rx.try_recv() {
            out.extend_from_slice(&chunk);
        }
        out
    }

    #[test]
    fn server_output_is_forwarded_to_the_client() {
        let (session, child_rx, _server_rx) = new_session(Direction::Upload);
        assert!(session.handle_server_output(b"\x18B00payload"));
        assert_eq!(drain(&child_rx), b"\x18B00payload".to_vec());
    }

    #[test]
    fn both_finish_frames_produce_over_and_out() {
        let (session, _child_rx, server_rx) = new_session(Direction::Upload);
        session.handle_server_output(b"**\x18B01");
        assert!(drain(&server_rx).is_empty(), "one side is not enough");
        session.pump_client_output(std::io::Cursor::new(b"**\x18B01".to_vec()));
        let sent = drain(&server_rx);
        assert!(sent.starts_with(OVER_AND_OUT), "{sent:?}");
        // Download direction writes it to the local client instead.
        let (session, child_rx, server_rx) = new_session(Direction::Download);
        session.handle_server_output(b"**\x18B01");
        session.pump_client_output(std::io::Cursor::new(b"**\x18B01".to_vec()));
        let sent_to_client = drain(&child_rx);
        assert!(sent_to_client.starts_with(b"**\x18B01OO\x08\x08"));
        // Only the cleanup cancel goes to the server, never Over and Out.
        let sent = drain(&server_rx);
        assert!(!sent.windows(4).any(|w| w == OVER_AND_OUT), "{sent:?}");
    }

    #[test]
    fn error_path_sends_the_cancel_sequence_both_ways() {
        let (session, child_rx, server_rx) = new_session(Direction::Upload);
        session.handle_error("Stopped");
        assert_eq!(drain(&server_rx), CANCEL_FULL_SEQUENCE.to_vec());
        assert_eq!(drain(&child_rx), CANCEL_FULL_SEQUENCE.to_vec());
        assert!(session.is_transferring_files());
    }

    #[test]
    fn finish_reports_saved_and_skipped_files() {
        let (session, _child_rx, server_rx) = new_session(Direction::Download);
        session.handle_stderr_line("Receiving: a.txt");
        session.handle_stderr_line("Receiving: b.txt");
        session.handle_stderr_line("sz: skipped: c.txt Skipped");
        session.finish();
        assert_eq!(session.recv_files(), vec!["a.txt", "b.txt"]);
        assert_eq!(session.skip_files(), vec!["c.txt"]);
        assert_eq!(drain(&server_rx), CANCEL_FULL_SEQUENCE.to_vec());
    }

    #[test]
    fn server_cancel_sequences_are_recognised() {
        assert!(ZmodemSession::server_cancelled(b"xx\x18\x18\x18\x18\x18"));
        assert!(ZmodemSession::server_cancelled(b"cannot open /etc/x"));
        assert!(!ZmodemSession::server_cancelled(b"**\x18B01"));
    }
}
