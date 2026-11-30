//! Port of the pure parsing half of `trzsz/drag.go`: recognising dropped file
//! paths in the terminal input.
//!
//! The upload wiring (Go `uploadDragFiles`) needs the running `trz` and is not
//! hooked into the wrapper yet; this module is what it will call.

use std::path::{Path, PathBuf};

/// Port of Go `dragFilesInfo`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DragFilesInfo {
    pub files: Vec<String>,
    pub has_dir: bool,
    /// Set while the dragged path is still being typed.
    pub prefix: bool,
    pub tmux_pane_id: String,
    pub tmux_blocks: usize,
}

/// Port of Go `detectDragFiles`: paste markers, warp terminal prefixes and the
/// platform specific path parsing. tmux control mode decoding comes with the
/// relay.
pub fn detect_drag_files(buf: &[u8]) -> DragFilesInfo {
    detect_drag_files_with(buf, crate::proto::transfer::affected_by_windows())
}

/// Same as [`detect_drag_files`] with the platform branch forced. Tests use it
/// so they never race on the global `AFFECTED_BY_WINDOWS` flag.
pub fn detect_drag_files_with(buf: &[u8], windows: bool) -> DragFilesInfo {
    let mut info = DragFilesInfo::default();
    if buf.len() < 2 {
        // fast return for keystrokes
        return info;
    }

    let mut buf = buf;

    if buf.len() > 5 && contains(buf, b"\x1b[20") {
        let filtered = replace_all(buf, b"\x1b[200~", b"");
        let filtered = replace_all(&filtered, b"\x1b[201~", b"");
        if filtered.is_empty() {
            return info;
        }
        parse_platform(&filtered, &mut info, windows);
        return info;
    }

    if buf[0] == b'\x10' {
        // for old warp terminal
        buf = &buf[1..];
        if buf.len() < 2 {
            return info;
        }
    }
    if buf[0] == 0x1b && buf.len() > 4 && buf[1] == b'i' && buf[2] == 0x10 {
        // for new warp terminal
        buf = &buf[3..];
    }

    parse_platform(buf, &mut info, windows);
    info
}

fn parse_platform(buf: &[u8], info: &mut DragFilesInfo, windows: bool) {
    if windows {
        detect_drag_files_on_windows(buf, info);
    } else {
        detect_drag_files_on_unix(buf, info);
    }
}

/// Port of the POSIX branch: shell-split, every token must be an existing
/// absolute path.
fn detect_drag_files_on_unix(buf: &[u8], info: &mut DragFilesInfo) {
    let Ok(text) = std::str::from_utf8(buf) else {
        return;
    };
    let Some(paths) = shlex::split(text) else {
        info.files.clear();
        return;
    };

    for path in paths {
        if path.len() < 2 || !path.starts_with('/') {
            info.files.clear();
            return;
        }
        if !detect_file_path(&path, info) {
            info.files.clear();
            if !info.prefix && is_dir_prefix(&path) {
                info.prefix = true;
            }
            return;
        }
        info.prefix = true;
    }
}

/// Port of Go `isDirPrefix`.
fn is_dir_prefix(abs_path: &str) -> bool {
    let Some(parent) = Path::new(abs_path).parent() else {
        return false;
    };
    let mut info = DragFilesInfo::default();
    detect_file_path(&parent.to_string_lossy(), &mut info) && info.has_dir
}

/// Port of Go `detectFilePath`.
fn detect_file_path(path: &str, info: &mut DragFilesInfo) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.is_dir() {
        info.has_dir = true;
        info.files.push(path.to_string());
        return true;
    }
    if meta.is_file() {
        info.files.push(path.to_string());
        return true;
    }
    false
}

/// Port of `detectDragFilesOnWindows`: drive letter paths and MSYS `/c/...`
/// input. The `cygpath` fallback for Cygwin paths is not implemented.
fn detect_drag_files_on_windows(buf: &[u8], info: &mut DragFilesInfo) {
    let text = String::from_utf8_lossy(buf);
    let rest = text.as_ref();

    if rest.starts_with('/') {
        // MSYS style `/c/Users/...`
        let mut converted = Vec::new();
        let mut cursor = rest;
        loop {
            cursor = cursor.trim_start_matches([' ', '\'', '"', '\r', '\n']);
            if !cursor.starts_with('/') {
                break;
            }
            let (path, left) = next_win_path(cursor);
            if path.is_empty() {
                break;
            }
            converted.push(path);
            if left.len() == cursor.len() {
                break;
            }
            cursor = left;
        }
        for path in converted {
            if !detect_file_path(&path, info) {
                info.files.clear();
                return;
            }
            info.prefix = true;
        }
        return;
    }

    // `"C:\path with spaces"` and friends.
    let mut cursor = rest;
    while let Some(start) = find_drive_letter(cursor) {
        cursor = &cursor[start..];
        let (path, left) = next_win_path(cursor);
        if path.is_empty() {
            info.files.clear();
            return;
        }
        if !detect_file_path(&path, info) {
            info.files.clear();
            return;
        }
        info.prefix = true;
        if left.len() == cursor.len() {
            break;
        }
        cursor = left;
    }
}

fn find_drive_letter(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    (0..bytes.len().saturating_sub(1)).find(|&i| {
        bytes[i].is_ascii_alphabetic()
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            && (bytes[i + 1] == b':' || bytes[i + 1] == b'/')
    })
}

/// Port of Go `nextWinPath`: returns the path and the remaining input.
pub fn next_win_path(text: &str) -> (String, &str) {
    let bytes = text.as_bytes();
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'\'' || bytes[i] == b'"') {
        i += 1;
    }
    let start = i;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' || b == b'"' || b == b'\r' || b == b'\n' {
            break;
        }
        i += 1;
    }
    let raw = text[start..i].trim();
    let path = if raw.starts_with('/') {
        unix_path_to_win_path(raw)
    } else {
        raw.to_string()
    };
    (path, &text[i..])
}

/// Port of Go `unixPathToWinPath`.
pub fn unix_path_to_win_path(path: &str) -> String {
    if path.len() > 2
        && path.starts_with('/')
        && path.as_bytes()[1].is_ascii_alphabetic()
        && path.as_bytes().get(2) == Some(&b'/')
    {
        let drive = path.chars().nth(1).unwrap().to_ascii_uppercase();
        return format!("{}:{}", drive, path[2..].replace('/', "\\"));
    }
    path.to_string()
}

/// Port of Go `isDriveLetter`.
pub fn is_drive_letter(b: u8) -> bool {
    b.is_ascii_alphabetic()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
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

/// Convenience for callers that only care about the paths.
pub fn dragged_paths(buf: &[u8]) -> Vec<PathBuf> {
    detect_drag_files(buf)
        .files
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "trzsz-rs-drag-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, b"x").unwrap();
        path
    }

    #[test]
    fn keystrokes_are_ignored() {
        assert!(detect_drag_files_with(b"a", false).files.is_empty());
        assert!(detect_drag_files_with(b"ls\r", false).files.is_empty());
    }

    #[test]
    fn detects_a_dropped_file() {
        let windows = cfg!(windows);
        let file = temp_file("dropped.txt");
        let input = format!("{}\r", file.to_string_lossy());
        let info = detect_drag_files_with(input.as_bytes(), windows);
        assert_eq!(info.files, vec![file.to_string_lossy().into_owned()]);
        assert!(!info.has_dir);
        assert!(info.prefix);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn bracketed_paste_markers_are_stripped() {
        let file = temp_file("bracketed.txt");
        let input = format!("\x1b[200~{}\x1b[201~\r", file.to_string_lossy());
        let info = detect_drag_files_with(input.as_bytes(), cfg!(windows));
        assert_eq!(info.files, vec![file.to_string_lossy().into_owned()]);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn missing_paths_are_dropped() {
        assert!(
            detect_drag_files_with(b"/definitely/not/here\r", false)
                .files
                .is_empty()
        );
    }

    #[test]
    fn directories_are_flagged() {
        let file = temp_file("in_dir.txt");
        let dir = file.parent().unwrap().to_string_lossy().into_owned();
        let input = format!("{dir}\r");
        let info = detect_drag_files_with(input.as_bytes(), cfg!(windows));
        assert_eq!(info.files, vec![dir]);
        assert!(info.has_dir);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn windows_path_helpers_match_go() {
        assert_eq!(
            unix_path_to_win_path("/c/Users/me/file.txt"),
            "C:\\Users\\me\\file.txt"
        );
        assert_eq!(unix_path_to_win_path("relative"), "relative");
        assert!(is_drive_letter(b'C'));
        assert!(!is_drive_letter(b'1'));

        let input = "C:\\Users\\me\\file with spaces.txt\r";
        let (path, rest) = next_win_path(input);
        assert_eq!(path, "C:\\Users\\me\\file with spaces.txt");
        assert_eq!(rest, "\r");
    }
}
