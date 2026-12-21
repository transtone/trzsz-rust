//! Cross-thread control of a running transfer: Go's `pauseTransferringFiles`,
//! `resumeTransferringFiles`, `stopTransferringFiles`, `checkStopAndPause` and
//! the Ctrl-C confirmation of `ctrlc.go`, behind one `Arc`.
//!
//! `Transfer` owns a `Arc<TransferControl>`; the wrapper's stdin pump, the
//! signal thread and library callers (Go `TrzszFilter.Set*` / `Stop*`) hold
//! clones. Only state that other threads may touch lives here.

use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};

use super::buffer::TrzszBuffer;
use super::error::TrzszError;

/// What the operator picked in the Ctrl-C prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopChoice {
    /// `Stop and keep transferred files`.
    Keep,
    /// `Stop and delete transferred files`.
    Delete,
    /// `Continue to transfer remaining files`.
    Continue,
}

/// Port of Go `transformPromptInput`, collapsed to the actions it produces.
///
/// Go renders a three item select list driven by arrow keys / j / k; the Rust
/// port takes the choice directly: `y` keep, `d` delete, `n` / Ctrl-C / Esc
/// continue. Returns `None` while the operator has not decided yet.
pub fn prompt_choice(buf: &[u8]) -> Option<StopChoice> {
    match buf {
        b"y" | b"Y" => Some(StopChoice::Keep),
        b"d" | b"D" => Some(StopChoice::Delete),
        b"n" | b"N" | b"\x03" | b"\x1b" | b"q" | b"Q" => Some(StopChoice::Continue),
        _ => None,
    }
}

/// Prompt text written when the operator hits Ctrl-C mid transfer.
pub const PROMPT_TEXT: &str =
    "\r\nStop transferring files? [y] stop and keep, [d] stop and delete, [n] continue: ";

/// Port of the atomic half of Go `trzszTransfer`.
pub struct TransferControl {
    pausing: AtomicBool,
    pause_idx: AtomicU32,
    pause_begin_time: AtomicI64,
    stopped: AtomicBool,
    stop_and_delete: AtomicBool,
    clean_timeout_ms: AtomicI64,
    /// Set while the Ctrl-C prompt is waiting for a key.
    prompting: AtomicBool,
    /// Set once the transfer actually owns the session.
    ///
    /// It stays clear while the client is still asking the user something (the
    /// upload / download picker): during that time the terminal must keep working
    /// — server output forwarded and keystrokes reaching the remote shell — or the
    /// only symptom is a frozen session and Enter that does nothing.
    accepting: AtomicBool,
    /// Client input sink while prompting (the stdout the prompt is drawn on).
    prompt_out: Mutex<Option<Box<dyn Write + Send>>>,
    stop_tx: crossbeam_channel::Sender<()>,
    buf_tx: crossbeam_channel::Sender<Vec<u8>>,
}

impl TransferControl {
    pub fn new(buffer: &TrzszBuffer) -> Self {
        Self {
            pausing: AtomicBool::new(false),
            pause_idx: AtomicU32::new(0),
            pause_begin_time: AtomicI64::new(0),
            stopped: AtomicBool::new(false),
            stop_and_delete: AtomicBool::new(false),
            clean_timeout_ms: AtomicI64::new(100),
            prompting: AtomicBool::new(false),
            accepting: AtomicBool::new(false),
            prompt_out: Mutex::new(None),
            stop_tx: buffer.stop_sender(),
            buf_tx: buffer.sender(),
        }
    }

    /// Port of Go `pauseTransferringFiles`.
    pub fn pause(&self) {
        if self.pausing.swap(true, Ordering::SeqCst) {
            return;
        }
        self.pause_idx.fetch_add(1, Ordering::SeqCst);
        let _ = self.pause_begin_time.compare_exchange(
            0,
            now_millis(),
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }

    /// Port of Go `resumeTransferringFiles`. Returns `true` when a running
    /// pause was actually resumed, so the caller can restore the read timeout.
    pub fn resume(&self) -> bool {
        self.pause_begin_time.store(0, Ordering::SeqCst);
        self.pausing.swap(false, Ordering::SeqCst)
    }

    pub fn is_pausing(&self) -> bool {
        self.pausing.load(Ordering::SeqCst)
    }

    pub fn pause_idx(&self) -> u32 {
        self.pause_idx.load(Ordering::SeqCst)
    }

    pub fn pause_begin_time(&self) -> i64 {
        self.pause_begin_time.load(Ordering::SeqCst)
    }

    /// Port of Go `stopTransferringFiles`: `max_chunk_time * 2`, min 500 ms.
    pub fn stop(&self, stop_and_delete: bool, max_chunk_time: std::time::Duration) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        self.stop_and_delete
            .store(stop_and_delete, Ordering::SeqCst);
        let clean = (max_chunk_time * 2).max(std::time::Duration::from_millis(500));
        self.clean_timeout_ms
            .store(clean.as_millis() as i64, Ordering::SeqCst);
        let _ = self.stop_tx.try_send(());
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Clone of the transfer's input buffer sender, so the filter can hand
    /// server bytes to a running transfer.
    pub fn buffer_sender(&self) -> crossbeam_channel::Sender<Vec<u8>> {
        self.buf_tx.clone()
    }

    /// Port of Go `cleanInput`'s `stopped.Store(true)`.
    pub fn mark_stopped(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    pub fn clean_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.clean_timeout_ms.load(Ordering::SeqCst).max(0) as u64)
    }

    /// Port of Go `checkStop`.
    pub fn check_stop(&self) -> Result<(), TrzszError> {
        if self.stop_and_delete.load(Ordering::SeqCst) {
            return Err(TrzszError::stopped_and_deleted());
        }
        if self.stopped.load(Ordering::SeqCst) {
            return Err(TrzszError::stopped());
        }
        Ok(())
    }

    /// Port of Go `handleInputCtrlC`: ask before stopping on protocol 3+.
    pub fn handle_input_ctr_c(&self, ask: bool) {
        if ask {
            self.start_prompt();
        } else {
            self.stop(false, std::time::Duration::ZERO);
        }
    }

    /// Port of Go `confirmStopTransfer` up to the prompt being displayed: the
    /// transfer pauses and the caller collects the operator's answer with
    /// [`Self::handle_client_input`].
    pub fn start_prompt(&self) {
        if self.prompting.swap(true, Ordering::SeqCst) {
            return;
        }
        self.pause();
        self.write_prompt(PROMPT_TEXT.as_bytes());
    }

    pub fn is_prompting(&self) -> bool {
        self.prompting.load(Ordering::SeqCst)
    }

    /// Whether the transfer has taken the stream over (Go sets `filter.transfer`
    /// before its picker runs; we only do so once the picker is done, so the
    /// terminal stays alive while the dialog is up).
    pub fn is_accepting(&self) -> bool {
        self.accepting.load(Ordering::SeqCst)
    }

    pub fn set_accepting(&self, accepting: bool) {
        self.accepting.store(accepting, Ordering::SeqCst);
    }

    /// Where the prompt is drawn (Go `promptWriter` over `clientOut`).
    pub fn set_prompt_output(&self, out: Box<dyn Write + Send>) {
        if let Ok(mut slot) = self.prompt_out.lock() {
            *slot = Some(out);
        }
    }

    fn write_prompt(&self, text: &[u8]) {
        if let Ok(mut slot) = self.prompt_out.lock()
            && let Some(out) = slot.as_mut()
        {
            let _ = out.write_all(text);
            let _ = out.flush();
        }
    }

    /// Port of Go `handleClientInput` without tmux control mode: feed client
    /// keystrokes to the Ctrl-C prompt, or treat a lone Ctrl-C as a stop.
    pub fn handle_client_input(&self, buf: &[u8]) {
        if self.is_prompting() {
            self.apply_prompt_input(buf);
            return;
        }
        if buf == b"\x03" {
            self.handle_input_ctr_c(true);
        }
    }

    /// Applies one keystroke (or paste) to the open prompt.
    pub fn apply_prompt_input(&self, buf: &[u8]) {
        let Some(choice) = prompt_choice(buf) else {
            return;
        };
        self.prompting.store(false, Ordering::SeqCst);
        match choice {
            StopChoice::Continue => {
                self.resume();
                self.write_prompt(b"\r\n");
            }
            StopChoice::Keep => {
                self.write_prompt(b"\r\n");
                self.stop(false, std::time::Duration::ZERO);
            }
            StopChoice::Delete => {
                self.write_prompt(b"\r\n");
                self.stop(true, std::time::Duration::ZERO);
            }
        }
    }
}

pub(crate) fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_control() -> TransferControl {
        TransferControl::new(&TrzszBuffer::new())
    }

    #[test]
    fn pause_and_resume_flip_the_flag_once() {
        let control = new_control();
        assert!(!control.is_pausing());
        control.pause();
        control.pause();
        assert!(control.is_pausing());
        assert_eq!(control.pause_idx(), 1);
        assert!(control.pause_begin_time() > 0);
        assert!(control.resume());
        assert!(!control.is_pausing());
        assert_eq!(control.pause_begin_time(), 0);
        assert!(!control.resume(), "second resume has nothing to restore");
    }

    #[test]
    fn stop_marks_stop_and_delete_and_a_clean_timeout() {
        let control = new_control();
        control.stop(true, std::time::Duration::from_millis(300));
        assert!(control.is_stopped());
        assert_eq!(
            control.check_stop().unwrap_err().message(),
            super::super::error::STOPPED_AND_DELETED_MESSAGE
        );
        assert_eq!(
            control.clean_timeout(),
            std::time::Duration::from_millis(600)
        );
    }

    #[test]
    fn clean_timeout_has_a_floor() {
        let control = new_control();
        control.stop(false, std::time::Duration::ZERO);
        assert_eq!(
            control.clean_timeout(),
            std::time::Duration::from_millis(500)
        );
        assert_eq!(
            control.check_stop().unwrap_err().message(),
            super::super::error::STOPPED_MESSAGE
        );
    }

    #[test]
    fn prompt_keeps_the_transfer_on_continue() {
        let control = new_control();
        control.start_prompt();
        assert!(control.is_prompting());
        assert!(control.is_pausing());
        control.handle_client_input(b"n");
        assert!(!control.is_prompting());
        assert!(!control.is_pausing());
        assert!(!control.is_stopped());
    }

    #[test]
    fn prompt_deletes_on_d_and_keeps_on_y() {
        let control = new_control();
        control.start_prompt();
        control.handle_client_input(b"d");
        assert!(control.is_stopped());
        assert_eq!(
            control.check_stop().unwrap_err().message(),
            super::super::error::STOPPED_AND_DELETED_MESSAGE
        );

        let control = new_control();
        control.start_prompt();
        control.handle_client_input(b"y");
        assert!(control.is_stopped());
        assert_eq!(
            control.check_stop().unwrap_err().message(),
            super::super::error::STOPPED_MESSAGE
        );
    }

    #[test]
    fn ctrl_c_opens_the_prompt_and_escape_continues() {
        let control = new_control();
        control.handle_client_input(b"\x03");
        assert!(control.is_prompting());
        control.handle_client_input(b"\x1b");
        assert!(!control.is_prompting());
        assert!(!control.is_stopped());
    }

    #[test]
    fn prompt_ignores_unrelated_keys() {
        let control = new_control();
        control.start_prompt();
        control.handle_client_input(b"x");
        assert!(control.is_prompting());
        assert!(control.is_pausing());
    }

    #[test]
    fn single_n_means_continue() {
        assert_eq!(prompt_choice(b"n"), Some(StopChoice::Continue));
    }
}
