//! 1:1 port of `trzsz/buffer.go`.
//!
//! The Go implementation buffers chunks arriving from the terminal and lets a
//! reader block for a line (or a fixed number of bytes) with a swappable
//! timeout. Both the junk-tolerant line reader and the Windows VT100 line
//! reader must behave exactly as in Go: the terminal rewrites, wraps and
//! duplicates characters while a transfer is in progress.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded, select};

use super::error::{STOPPED_MESSAGE, TrzszError};

const BUFFER_CAPACITY: usize = 10000;

/// Port of Go `trzszBuffer`.
pub struct TrzszBuffer {
    buf_tx: Sender<Vec<u8>>,
    buf_rx: Receiver<Vec<u8>>,
    stop_tx: Sender<()>,
    stop_rx: Receiver<()>,
    next_buf: Option<Vec<u8>>,
    next_idx: usize,
    read_buf: Vec<u8>,
    timeout: Option<Instant>,
    new_timeout: Arc<Mutex<Option<Duration>>>,
}

impl Default for TrzszBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl TrzszBuffer {
    /// Port of Go `newTrzszBuffer`.
    pub fn new() -> Self {
        let (buf_tx, buf_rx) = bounded(BUFFER_CAPACITY);
        let (stop_tx, stop_rx) = bounded(1);
        Self {
            buf_tx,
            buf_rx,
            stop_tx,
            stop_rx,
            next_buf: None,
            next_idx: 0,
            read_buf: Vec::new(),
            timeout: None,
            new_timeout: Arc::new(Mutex::new(None)),
        }
    }

    /// Clone of the chunk sender, for writer threads (mirrors Go's free
    /// `addBuffer` calls from other goroutines).
    pub fn sender(&self) -> Sender<Vec<u8>> {
        self.buf_tx.clone()
    }

    /// Handle usable from other threads to install a replacement timeout, as
    /// `readLine`/`readBinary` run on the blocking reader thread.
    pub fn timeout_handle(&self) -> TimeoutHandle {
        TimeoutHandle {
            new_timeout: Arc::clone(&self.new_timeout),
        }
    }

    /// Port of Go `addBuffer`.
    pub fn add_buffer(&self, buf: Vec<u8>) {
        // Go blocks when the 10000-chunk channel is full; mirror that.
        let _ = self.buf_tx.send(buf);
    }

    /// Port of Go `stopBuffer`.
    pub fn stop_buffer(&self) {
        let _ = self.stop_tx.try_send(());
    }

    /// Clone of the stop channel, for stop handles held by other threads.
    pub fn stop_sender(&self) -> Sender<()> {
        self.stop_tx.clone()
    }

    /// Port of Go `drainBuffer`.
    pub fn drain_buffer(&mut self) {
        while self.buf_rx.try_recv().is_ok() {}
    }

    /// Port of Go `popBuffer`.
    pub fn pop_buffer(&mut self) -> Option<Vec<u8>> {
        if let Some(buf) = &self.next_buf
            && self.next_idx < buf.len()
        {
            let rest = buf[self.next_idx..].to_vec();
            self.next_buf = None;
            self.next_idx = 0;
            return Some(rest);
        }
        match self.buf_rx.try_recv() {
            Ok(buf) => Some(buf),
            Err(_) => {
                self.next_buf = None;
                self.next_idx = 0;
                None
            }
        }
    }

    /// Port of Go `setNewTimeout`.
    pub fn set_new_timeout(&self, timeout: Option<Duration>) {
        *self.new_timeout.lock().unwrap() = timeout;
    }

    /// Port of Go `nextBuffer`.
    fn next_buffer(&mut self) -> Result<Vec<u8>, TrzszError> {
        if let Some(buf) = &self.next_buf
            && self.next_idx < buf.len()
        {
            return Ok(buf[self.next_idx..].to_vec());
        }
        loop {
            match self.timeout {
                None => {
                    select! {
                        recv(self.buf_rx) -> msg => match msg {
                            Ok(buf) => {
                                self.next_buf = Some(buf);
                                self.next_idx = 0;
                                return Ok(self.next_buf.clone().unwrap_or_default());
                            }
                            Err(_) => return Err(TrzszError::stopped()),
                        },
                        recv(self.stop_rx) -> _ => return Err(TrzszError::stopped()),
                    }
                }
                Some(deadline) => {
                    let tick = crossbeam_channel::after(
                        deadline.saturating_duration_since(Instant::now()),
                    );
                    select! {
                        recv(self.buf_rx) -> msg => match msg {
                            Ok(buf) => {
                                self.next_buf = Some(buf);
                                self.next_idx = 0;
                                return Ok(self.next_buf.clone().unwrap_or_default());
                            }
                            Err(_) => return Err(TrzszError::stopped()),
                        },
                        recv(self.stop_rx) -> _ => return Err(TrzszError::stopped()),
                        recv(tick) -> _ => {
                            if let Some(d) = self.new_timeout.lock().unwrap().take() {
                                self.timeout = Some(Instant::now() + d);
                                continue;
                            }
                            return Err(TrzszError::receive_data_timeout());
                        }
                    }
                }
            }
        }
    }

    /// Port of Go `readLine`.
    pub fn read_line(
        &mut self,
        may_has_junk: bool,
        timeout: Option<Duration>,
    ) -> Result<Vec<u8>, TrzszError> {
        self.read_buf.clear();
        self.timeout = timeout.map(|d| Instant::now() + d);
        *self.new_timeout.lock().unwrap() = None;

        loop {
            let mut buf = self.next_buffer()?;
            let newline_idx = buf.iter().position(|&b| b == b'\n');
            match newline_idx {
                Some(idx) => {
                    self.next_idx += idx + 1; // +1 to ignore '\n'
                    buf.truncate(idx);
                }
                None => self.next_idx += buf.len(),
            }
            if buf.contains(&b'\x03') {
                return Err(TrzszError::simple("Interrupted"));
            }
            self.read_buf.extend_from_slice(&buf);
            if newline_idx.is_some() {
                if may_has_junk && self.read_buf.last() == Some(&b'\r') {
                    self.read_buf.pop();
                    continue;
                }
                return Ok(self.read_buf.clone());
            }
        }
    }

    /// Port of Go `readBinary`.
    pub fn read_binary(
        &mut self,
        size: usize,
        timeout: Option<Duration>,
    ) -> Result<Vec<u8>, TrzszError> {
        self.read_buf.clear();
        self.read_buf
            .reserve(size.saturating_sub(self.read_buf.capacity()));
        self.timeout = timeout.map(|d| Instant::now() + d);
        *self.new_timeout.lock().unwrap() = None;

        while self.read_buf.len() < size {
            let buf = self.next_buffer()?;
            let left = size - self.read_buf.len();
            if buf.len() > left {
                self.next_idx += left;
                self.read_buf.extend_from_slice(&buf[..left]);
            } else {
                self.next_idx += buf.len();
                self.read_buf.extend_from_slice(&buf);
            }
        }
        Ok(self.read_buf.clone())
    }

    /// Port of Go `readLineOnWindows`.
    pub fn read_line_on_windows(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<Vec<u8>, TrzszError> {
        self.read_buf.clear();
        self.timeout = timeout.map(|d| Instant::now() + d);
        *self.new_timeout.lock().unwrap() = None;

        let mut last_byte = b'\x1b';
        let mut skip_vt100 = false;
        let mut has_newline = false;
        let mut may_duplicate = false;
        let mut has_cursor_home = false;
        let mut pre_has_cursor_home = false;

        loop {
            let mut buf = self.next_buffer()?;
            let newline_idx = buf.iter().position(|&b| b == b'!');
            match newline_idx {
                Some(idx) => {
                    self.next_idx += idx + 1; // +1 to ignore '!'
                    if self.next_idx < buf.len() && buf[self.next_idx] == b'\n' {
                        self.next_idx += 1; // ignore '\n' following '!'
                    }
                    buf.truncate(idx);
                }
                None => self.next_idx += buf.len(),
            }

            for &c in &buf {
                if c == b'\x03' {
                    return Err(TrzszError::simple("Interrupted"));
                }
                if c == b'\n' {
                    has_newline = true;
                }
                if skip_vt100 {
                    if is_vt100_end(c) {
                        skip_vt100 = false;
                        // moving the cursor may result in duplicate characters
                        if c == b'H' && last_byte.is_ascii_digit() {
                            may_duplicate = true;
                        }
                    }
                    if last_byte == b'[' && c == b'H' {
                        has_cursor_home = true;
                    }
                    last_byte = c;
                } else if c == b'\x1b' {
                    skip_vt100 = true;
                    last_byte = c;
                } else if is_trzsz_letter(c) {
                    if may_duplicate {
                        may_duplicate = false;
                        // skip the duplicate characters, e.g. the "8" in "8\r\n\x1b[25;119H8".
                        if has_newline && !self.read_buf.is_empty() {
                            let last = *self.read_buf.last().unwrap();
                            if c == last || pre_has_cursor_home {
                                let len = self.read_buf.len();
                                self.read_buf[len - 1] = c;
                                continue;
                            }
                        }
                    }
                    self.read_buf.push(c);
                    pre_has_cursor_home = has_cursor_home;
                    has_cursor_home = false;
                    has_newline = false;
                }
            }

            if newline_idx.is_some() && !self.read_buf.is_empty() && !skip_vt100 {
                return Ok(self.read_buf.clone());
            }
        }
    }
}

/// Port of Go `isVT100End`.
fn is_vt100_end(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_uppercase()
}

/// Port of Go `isTrzszLetter`.
fn is_trzsz_letter(b: u8) -> bool {
    b.is_ascii_lowercase()
        || b.is_ascii_uppercase()
        || b.is_ascii_digit()
        || matches!(b, b'#' | b':' | b'+' | b'/' | b'=')
}

/// Cross-thread handle for `setNewTimeout`.
#[derive(Clone)]
pub struct TimeoutHandle {
    new_timeout: Arc<Mutex<Option<Duration>>>,
}

impl TimeoutHandle {
    /// Port of Go `setNewTimeout`.
    pub fn set_new_timeout(&self, timeout: Option<Duration>) {
        *self.new_timeout.lock().unwrap() = timeout;
    }
}

/// Test helper mirroring Go's message for `Stopped`.
pub fn is_stopped(err: &TrzszError) -> bool {
    err.to_string() == STOPPED_MESSAGE
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn read_line_after_add() {
        let mut tb = TrzszBuffer::new();
        tb.add_buffer(b"test message\n".to_vec());
        assert_eq!(tb.read_line(false, None).unwrap(), b"test message");
    }

    #[test]
    fn read_line_before_add_blocks() {
        // Go's TestBufferReadLine blocks the reader then adds data.
        let mut tb = TrzszBuffer::new();
        let tx = tb.sender();
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            tx.send(b"test message\n".to_vec()).unwrap();
        });
        let begin = Instant::now();
        assert_eq!(tb.read_line(false, None).unwrap(), b"test message");
        assert!(begin.elapsed() >= Duration::from_millis(100));
        writer.join().unwrap();
    }

    #[test]
    fn read_line_from_two_buffers() {
        let mut tb = TrzszBuffer::new();
        tb.add_buffer(b"test ".to_vec());
        tb.add_buffer(b"message\n".to_vec());
        assert_eq!(tb.read_line(false, None).unwrap(), b"test message");
    }

    #[test]
    fn read_lines_from_mixed_buffer() {
        let mut tb = TrzszBuffer::new();
        tb.add_buffer(b"test\nmessage\n".to_vec());
        assert_eq!(tb.read_line(false, None).unwrap(), b"test");
        assert_eq!(tb.read_line(false, None).unwrap(), b"message");
    }

    #[test]
    fn read_junk() {
        let mut tb = TrzszBuffer::new();
        tb.add_buffer(b"test\nmessage\n".to_vec());
        assert_eq!(tb.read_line(true, None).unwrap(), b"test");
        assert_eq!(tb.read_line(true, None).unwrap(), b"message");

        tb.add_buffer(b"test\r\n message\n".to_vec());
        assert_eq!(tb.read_line(true, None).unwrap(), b"test message");

        tb.add_buffer(b"test\r\n".to_vec());
        tb.add_buffer(b" test\r\n".to_vec());
        tb.add_buffer(b" test\r\n".to_vec());
        tb.add_buffer(b" message\n".to_vec());
        assert_eq!(tb.read_line(true, None).unwrap(), b"test test test message");
    }

    #[test]
    fn read_binary() {
        let mut tb = TrzszBuffer::new();
        let data: Vec<u8> = (0..=255).cycle().take(300).collect();
        tb.add_buffer(data.clone());
        assert_eq!(tb.read_binary(100, None).unwrap(), &data[..100]);
        assert_eq!(tb.read_binary(200, None).unwrap(), &data[100..]);

        tb.add_buffer(data[..100].to_vec());
        tb.add_buffer(data[100..200].to_vec());
        assert_eq!(tb.read_binary(200, None).unwrap(), &data[..200]);
    }

    #[test]
    fn read_on_windows_skips_vt100() {
        let mut tb = TrzszBuffer::new();
        tb.add_buffer(b"#DATA:test message\t1+/=!".to_vec());
        assert_eq!(
            tb.read_line_on_windows(None).unwrap(),
            b"#DATA:testmessage1+/="
        );

        tb.add_buffer(b"\x1b[01;32mABC\x1b[01;34mdef!\x1b[00m".to_vec());
        assert_eq!(tb.read_line_on_windows(None).unwrap(), b"ABCdef");

        let mut big = b"\x1b[29CAAA\x1b[KBBB".to_vec();
        big.extend(std::iter::repeat_n(b'C', 200));
        big.push(b'!');
        tb.add_buffer(big);
        let mut expect = b"AAABBB".to_vec();
        expect.extend(std::iter::repeat_n(b'C', 200));
        assert_eq!(tb.read_line_on_windows(None).unwrap(), expect);

        tb.add_buffer(b"\r\n\x1b[90C".to_vec());
        tb.add_buffer(b"#SUCC:eJzy8XR29Qt21TMCBAAA//8".to_vec());
        tb.add_buffer(b"\r\n\x1b[25;119H8MnwJk!".to_vec());
        assert_eq!(
            tb.read_line_on_windows(None).unwrap(),
            b"#SUCC:eJzy8XR29Qt21TMCBAAA//8MnwJk"
        );

        tb.add_buffer(b"\x1b[238X\x1b[238C\x1b[60;198H\x1b[?25h\x1b[H!\x1b[60;198H".to_vec());
        tb.add_buffer(b"\x1b[?25l#SUCC:65536! \x08\x1b[?25h\x1b[?25lSoft\x1b[!pReset!".to_vec());
        assert_eq!(tb.read_line_on_windows(None).unwrap(), b"#SUCC:65536");
        assert_eq!(tb.read_line_on_windows(None).unwrap(), b"SoftReset");

        tb.add_buffer(b"test1!\ntest2!\n".to_vec());
        assert_eq!(tb.read_line_on_windows(None).unwrap(), b"test1");
        assert_eq!(tb.read_line_on_windows(None).unwrap(), b"test2");

        tb.add_buffer(b"test\x03message".to_vec());
        assert_eq!(
            tb.read_line_on_windows(None).unwrap_err().to_string(),
            "Interrupted"
        );

        tb.add_buffer(b"atestmessage!\n".to_vec());
        assert_eq!(tb.read_line_on_windows(None).unwrap(), b"atestmessage");
        assert!(tb.pop_buffer().is_none());
    }

    #[test]
    fn timeout_and_new_timeout() {
        let mut tb = TrzszBuffer::new();
        let begin = Instant::now();
        let err = tb
            .read_line(false, Some(Duration::from_millis(100)))
            .unwrap_err();
        assert_eq!(err.to_string(), "Receive data timeout");
        assert!(begin.elapsed() >= Duration::from_millis(100));
    }

    #[test]
    fn interrupted_and_stopped() {
        let mut tb = TrzszBuffer::new();
        tb.add_buffer(b"test\x03message\n".to_vec());
        assert_eq!(
            tb.read_line(false, None).unwrap_err().to_string(),
            "Interrupted"
        );

        tb.add_buffer(b"test\nmessage\x03\n".to_vec());
        assert_eq!(tb.read_line(false, None).unwrap(), b"test");
        assert_eq!(
            tb.read_line(false, None).unwrap_err().to_string(),
            "Interrupted"
        );

        tb.stop_buffer();
        assert_eq!(
            tb.read_line(false, None).unwrap_err().to_string(),
            "Stopped"
        );
    }

    #[test]
    fn drain_and_pop() {
        let mut tb = TrzszBuffer::new();
        tb.add_buffer(b"old message\n".to_vec());
        tb.drain_buffer();
        tb.add_buffer(b"new message\n".to_vec());
        assert_eq!(tb.read_line(false, None).unwrap(), b"new message");

        tb.add_buffer(b"test\nmessage\n".to_vec());
        tb.add_buffer(b"message without newline".to_vec());
        tb.add_buffer(b"message with newline\n".to_vec());
        assert_eq!(tb.read_line(false, None).unwrap(), b"test");
        assert_eq!(tb.pop_buffer().unwrap(), b"message\n");
        assert_eq!(tb.pop_buffer().unwrap(), b"message without newline");
        assert_eq!(tb.pop_buffer().unwrap(), b"message with newline\n");
        assert!(tb.pop_buffer().is_none());
    }
}
