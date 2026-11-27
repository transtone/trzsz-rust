//! Port of `TrzszFilter.detectOSC52` (`trzsz/filter.go:914`): OSC52 lets a
//! remote program put text on the local clipboard. The sequence arrives inline
//! in the terminal stream and may be split across reads.

use std::sync::Mutex;

use base64::Engine;

/// Writes decoded text to the local clipboard (Go's `writeToClipboard` var).
/// Callback that receives the decoded clipboard text.
type ClipboardSink = Box<dyn FnMut(&[u8]) + Send>;

/// The installed clipboard backend.
type ClipboardWriter = Option<ClipboardSink>;

static CLIPBOARD_WRITER: Mutex<ClipboardWriter> = Mutex::new(None);

/// Test hook / custom clipboard backend.
pub fn set_clipboard_writer(writer: ClipboardSink) {
    *CLIPBOARD_WRITER.lock().expect("clipboard lock") = Some(writer);
}

pub fn reset_clipboard_writer() {
    *CLIPBOARD_WRITER.lock().expect("clipboard lock") = None;
}

/// Port of Go `writeToClipboard`: base64 decode, then hand the text over.
pub fn write_to_clipboard(buf: &[u8]) {
    let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(buf) else {
        return;
    };
    if let Some(writer) = CLIPBOARD_WRITER.lock().expect("clipboard lock").as_mut() {
        writer(&decoded);
        return;
    }
    if let Ok(mut clipboard) = arboard::Clipboard::new() {
        let _ = clipboard.set_text(String::from_utf8_lossy(&decoded).into_owned());
    }
}

/// Port of Go `filter.osc52Sequence` + `detectOSC52`.
#[derive(Default)]
pub struct Osc52Detector {
    sequence: Option<Vec<u8>>,
}

impl Osc52Detector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed terminal output; complete sequences are written to the clipboard.
    pub fn detect(&mut self, buf: &[u8]) {
        let mut buf = buf;
        while !buf.is_empty() {
            if self.sequence.is_none() {
                loop {
                    let Some(pos) = find(buf, b"\x1b]52;") else {
                        return;
                    };
                    buf = &buf[pos + 5..];
                    if buf.len() < 2 {
                        return;
                    }
                    if (buf[0] == b'c' || buf[0] == b'p') && buf[1] == b';' {
                        buf = &buf[2..];
                        break;
                    }
                    buf = &buf[2..];
                }

                match buf.iter().position(|&b| b == 0x07 || b == 0x1b) {
                    None => {
                        self.sequence = Some(buf.to_vec());
                        return;
                    }
                    Some(pos) => {
                        write_to_clipboard(&buf[..pos]);
                        buf = &buf[pos + 1..];
                        continue;
                    }
                }
            }

            let pos = buf.iter().position(|&b| b == 0x07 || b == 0x1b);
            let sequence = self.sequence.as_mut().expect("sequence");
            match pos {
                None => {
                    sequence.extend_from_slice(buf);
                    if sequence.len() > 100_000 {
                        let suspicious = sequence.iter().any(|&b| {
                            !(b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=')
                        });
                        if suspicious {
                            // something went wrong, just ignore it
                            self.sequence = None;
                            return;
                        }
                    }
                    return;
                }
                Some(pos) => {
                    sequence.extend_from_slice(&buf[..pos]);
                    let sequence = self.sequence.take().expect("sequence");
                    write_to_clipboard(&sequence);
                    buf = &buf[pos + 1..];
                }
            }
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if haystack.len() < needle.len() {
        return None;
    }
    (0..=haystack.len() - needle.len()).find(|&i| &haystack[i..i + needle.len()] == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// The clipboard hook is process wide: these tests must not overlap.
    static CLIP_LOCK: Mutex<()> = Mutex::new(());

    fn capture() -> (Arc<Mutex<Vec<String>>>, ClipboardSink) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        (
            seen,
            Box::new(move |text: &[u8]| {
                sink.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(text).into_owned());
            }),
        )
    }

    #[test]
    fn writes_complete_sequence() {
        let _guard = CLIP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (seen, writer) = capture();
        set_clipboard_writer(writer);
        let payload = base64::engine::general_purpose::STANDARD.encode("hello clipboard");
        let mut detector = Osc52Detector::new();
        detector.detect(format!("\x1b]52;c;{payload}\x07").as_bytes());
        assert_eq!(*seen.lock().unwrap(), vec!["hello clipboard".to_string()]);
        reset_clipboard_writer();
    }

    #[test]
    fn handles_sequence_split_across_reads() {
        let _guard = CLIP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (seen, writer) = capture();
        set_clipboard_writer(writer);
        let payload = base64::engine::general_purpose::STANDARD.encode("split me");
        let text = format!("\x1b]52;c;{payload}\x1b\\");
        let mut detector = Osc52Detector::new();
        detector.detect(&text.as_bytes()[..10]);
        assert!(seen.lock().unwrap().is_empty());
        detector.detect(&text.as_bytes()[10..]);
        assert_eq!(*seen.lock().unwrap(), vec!["split me".to_string()]);
        reset_clipboard_writer();
    }

    #[test]
    fn ignores_unknown_selection_and_garbage() {
        let _guard = CLIP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (seen, writer) = capture();
        set_clipboard_writer(writer);
        let payload = base64::engine::general_purpose::STANDARD.encode("x");
        let mut detector = Osc52Detector::new();
        // selection "q" is skipped by Go (`buf = buf[2:]`), so nothing is copied
        detector.detect(format!("\x1b]52;q;{payload}\x07").as_bytes());
        assert!(seen.lock().unwrap().is_empty());
        detector.detect(b"no sequences here");
        assert!(seen.lock().unwrap().is_empty());
        reset_clipboard_writer();
    }

    #[test]
    fn ignores_invalid_base64() {
        let _guard = CLIP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (seen, writer) = capture();
        set_clipboard_writer(writer);
        let mut detector = Osc52Detector::new();
        detector.detect(b"\x1b]52;c;not base64 !!\x07");
        assert!(seen.lock().unwrap().is_empty());
        reset_clipboard_writer();
    }
}
