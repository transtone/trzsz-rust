//! Port of the detection half of `trzsz/zmodem.go`: recognising the `lrzsz`
//! handshake in the remote output so `trzsz -z` can drive the local `rz` / `sz`.
//!
//! Go shells out to the external `lrzsz` binaries (decision recorded in
//! `RUST_PORT_PLAN.md` §8), so the process plumbing is the same shape: this
//! module only answers "is zmodem starting, and in which direction".

/// Go's `kZDLE`.
pub const ZDLE: u8 = 0x18;

/// Go's `zmodemOverAndOut`.
pub const OVER_AND_OUT: &[u8] = b"OO\x08\x08";
/// Go's `zmodemCanNotOpenFile`.
pub const CANNOT_OPEN_FILE: &[u8] = b"cannot open ";
/// Go's `zmodemCancelSubSequence`.
pub const CANCEL_SUB_SEQUENCE: &[u8] = &[0x18; 5];
/// Go's `zmodemCancelFullSequence`.
pub const CANCEL_FULL_SEQUENCE: &[u8] = &[0x18; 10];

/// Which side receives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZmodemDirection {
    /// Remote `sz` sends to us (`rz`).
    Upload,
    /// Remote `rz` receives from us (`sz`).
    Download,
}

/// Port of Go `zmodemTransfer` (only the fields the detection needs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZmodemTransfer {
    pub direction: ZmodemDirection,
    pub auto_rename: bool,
}

/// Port of Go `detectZmodem`: `**\x18B0(0|1)` followed by 12 hex digits.
pub fn detect_zmodem(buf: &[u8], auto_rename: bool) -> Option<ZmodemTransfer> {
    let upload = detect_init(buf)?;
    if contains(buf, CANCEL_SUB_SEQUENCE) || contains(buf, CANNOT_OPEN_FILE) {
        return None;
    }
    Some(ZmodemTransfer {
        direction: if upload {
            ZmodemDirection::Upload
        } else {
            ZmodemDirection::Download
        },
        auto_rename,
    })
}

/// Port of the `zmodemInitRegexp` match: `\*\*\x18B0(0|1)[0-9a-f]{12}`.
fn detect_init(buf: &[u8]) -> Option<bool> {
    let mut i = 0;
    while i + 18 <= buf.len() {
        if buf[i] == b'*'
            && buf[i + 1] == b'*'
            && buf[i + 2] == ZDLE
            && buf[i + 3] == b'B'
            && buf[i + 4] == b'0'
            && (buf[i + 5] == b'0' || buf[i + 5] == b'1')
            && buf[i + 6..i + 18].iter().all(|b| is_lower_hex(*b))
        {
            return Some(buf[i + 5] == b'1');
        }
        i += 1;
    }
    None
}

/// Port of the `zmodemFinishRegexp` match: `\*\*\x18B08[0-9a-f]{12}`.
pub fn is_finished(buf: &[u8]) -> bool {
    let mut i = 0;
    while i + 18 <= buf.len() {
        if buf[i] == b'*'
            && buf[i + 1] == b'*'
            && buf[i + 2] == ZDLE
            && buf[i + 3] == b'B'
            && buf[i + 4] == b'0'
            && buf[i + 5] == b'8'
            && buf[i + 6..i + 18].iter().all(|b| is_lower_hex(*b))
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Port of `zmodemRecvFileRegexp`: `Receiving:\s*([^\r]+)`.
pub fn receiving_file(buf: &[u8]) -> Option<String> {
    extract_after(buf, b"Receiving:")
}

/// Port of `zmodemSendFileRegexp`: `Sending:\s*([^\r]+)`.
pub fn sending_file(buf: &[u8]) -> Option<String> {
    extract_after(buf, b"Sending:")
}

/// Port of `zmodemSkipFileRegexp` (the `sz: skipped:` / `file exists, skipped:`
/// variants).
pub fn skipped_file(buf: &[u8]) -> Option<String> {
    extract_after(buf, b"sz: skipped:")
        .or_else(|| extract_after(buf, b"file exists, skipped:"))
        .map(|name| name.trim_end_matches(" Skipped").trim_end().to_string())
}

fn extract_after(buf: &[u8], prefix: &[u8]) -> Option<String> {
    let idx = find(buf, prefix)?;
    let rest = &buf[idx + prefix.len()..];
    let start = rest
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(rest.len());
    let rest = &rest[start..];
    let end = rest.iter().position(|&b| b == b'\r').unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    Some(String::from_utf8_lossy(&rest[..end]).into_owned())
}

fn is_lower_hex(b: u8) -> bool {
    b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    find(haystack, needle).is_some()
}

/// Literal bytes Go writes back to the client.
pub fn finish_marker() -> &'static [u8] {
    OVER_AND_OUT
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(buf: &[u8], expect: Option<bool>) {
        let detected = detect_zmodem(buf, false);
        match expect {
            None => assert!(detected.is_none(), "expected no detection for {buf:?}"),
            Some(upload) => {
                let detected = detected.unwrap_or_else(|| panic!("no detection for {buf:?}"));
                assert_eq!(
                    detected.direction == ZmodemDirection::Upload,
                    upload,
                    "{buf:?}"
                );
            }
        }
    }

    /// Port of Go `TestDetectZmodem`.
    #[test]
    fn detect_matches_go() {
        check(b"**\x18B0100000023be50", Some(true));
        check(b"**\x18B0100000063f694", Some(true));
        check(b"**\x18B00000000000000", Some(false));
        check(b"rz\x0d**\x18B00000000000000", Some(false));

        check(b"**\x18B0100000023be50\x0d\x8a\x11", Some(true));
        check(b"**\x18B0100000063f694\x0d\x8a\x11", Some(true));
        check(b"**\x18B00000000000000\x0d\x8a\x11", Some(false));
        check(b"rz\x0d**\x18B00000000000000\x0d\x8a\x11", Some(false));

        // wrong escape byte, uppercase hex, missing leading `*`, truncated
        check(b"**\x19B0100000023be50\x0d\x8a\x11", None);
        check(b"**\x18B0100000023BE50\x0d\x8a\x11", None);
        check(b" *\x18B0100000023be50\x0d\x8a\x11", None);
        check(b"**\x18B0100000023be5", None);

        // cancelled / cannot open
        let mut cancelled = b"**\x18B0100000023be50".to_vec();
        cancelled.extend_from_slice(CANNOT_OPEN_FILE);
        check(&cancelled, None);

        let mut cancelled = b"**\x18B0100000063f694\x0d\x8a\x11".to_vec();
        cancelled.extend_from_slice(CANCEL_FULL_SEQUENCE);
        check(&cancelled, None);
    }

    #[test]
    fn detects_finish_marker() {
        assert!(is_finished(b"**\x18B0800000023be50"));
        assert!(!is_finished(b"**\x18B00000000000000"));
        assert!(!is_finished(b"garbage"));
    }

    #[test]
    fn extracts_file_names() {
        assert_eq!(
            receiving_file(b"Receiving: foo.bin\x0d100%"),
            Some("foo.bin".to_string())
        );
        assert_eq!(
            sending_file(b"Sending:   bar baz.txt\x0d"),
            Some("bar baz.txt".to_string())
        );
        assert_eq!(
            skipped_file(b"sz: skipped: old.txt Skipped\r"),
            Some("old.txt".to_string())
        );
        assert_eq!(receiving_file(b"nothing here"), None);
    }

    #[test]
    fn auto_rename_flag_is_carried() {
        let detected = detect_zmodem(b"**\x18B00000000000000", true).unwrap();
        assert!(detected.auto_rename);
        assert_eq!(detected.direction, ZmodemDirection::Download);
    }
}
