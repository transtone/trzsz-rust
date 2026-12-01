//! Go `resetTerm` output: the final message has to end the line and show the
//! cursor again. Without the trailing CRLF the shell prompt is glued to the
//! message, and because the tty was still in raw mode every `\n` staircases.

use trzsz::proto::transfer::term_reset_output;

#[test]
fn ends_the_line_and_shows_the_cursor_on_unix() {
    let text = term_reset_output("Saved 1 file/directory to .", false);
    assert!(text.starts_with("\x1b[u\x1b[0J"), "{text:?}");
    assert!(text.contains("Saved 1 file/directory to ."), "{text:?}");
    assert!(text.ends_with("\r\n\x1b[?25h"), "{text:?}");
    // Unix newlines are left alone: the tty translates them once raw mode is off.
    let multi = term_reset_output("a\nb", false);
    assert!(multi.contains("a\nb"), "{multi:?}");
}

#[test]
fn matches_the_windows_sequence() {
    let text = term_reset_output("line one\nline two", true);
    assert!(text.starts_with("\x1b[H\x1b[2J\x1b[?1049l"), "{text:?}");
    // Windows needs explicit CRLF for embedded newlines.
    assert!(text.contains("line one\r\nline two"), "{text:?}");
    assert!(text.ends_with("\r\n\x1b[?25h"), "{text:?}");
}
