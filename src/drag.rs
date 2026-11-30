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

/// Clipboard text reader, injectable for tests (Go reads it with
/// `clipboard.ReadAll` to tell a paste from a drop).
type ClipboardReader = Box<dyn Fn() -> String + Send + Sync>;

static CLIPBOARD_READER: std::sync::OnceLock<std::sync::Mutex<Option<ClipboardReader>>> =
    std::sync::OnceLock::new();

/// Test hook: override the clipboard contents.
pub fn set_clipboard_reader(reader: ClipboardReader) {
    let cell = CLIPBOARD_READER.get_or_init(|| std::sync::Mutex::new(None));
    *cell.lock().expect("clipboard reader lock") = Some(reader);
}

/// Test hook: go back to reading the real clipboard.
pub fn reset_clipboard_reader() {
    let cell = CLIPBOARD_READER.get_or_init(|| std::sync::Mutex::new(None));
    *cell.lock().expect("clipboard reader lock") = None;
}

fn clipboard_text() -> String {
    let cell = CLIPBOARD_READER.get_or_init(|| std::sync::Mutex::new(None));
    if let Some(reader) = cell.lock().expect("clipboard reader lock").as_ref() {
        return reader();
    }
    // Touching the clipboard needs a window system; skip it when we are not on
    // an interactive terminal (scripts, CI, the test harness).
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        return String::new();
    }
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.get_text())
        .unwrap_or_default()
}

/// Port of Go `detectDragFiles`: tmux control mode decoding, paste markers,
/// warp terminal prefixes, the clipboard check and the platform specific path
/// parsing.
///
/// The branch follows the real platform, exactly like Go's
/// `isRunningOnWindows()`; `SetAffectedByWindows` only affects the protocol.
pub fn detect_drag_files(buf: &[u8]) -> DragFilesInfo {
    detect_drag_files_with(buf, cfg!(windows))
}

/// Same as [`detect_drag_files`] with the platform branch forced. Tests use it
/// so they never race on the global `AFFECTED_BY_WINDOWS` flag.
pub fn detect_drag_files_with(buf: &[u8], windows: bool) -> DragFilesInfo {
    let mut info = DragFilesInfo::default();
    if buf.len() < 2 {
        // fast return for keystrokes
        return info;
    }

    let raw_input = buf;
    let mut real_input = buf.to_vec();
    let mut owned: Option<Vec<u8>> = None;

    // tmux -CC: the paste arrives as `send -t %N 0x2f ...` commands.
    if buf[0] == b's'
        && buf.len() > 15
        && buf
            .split(|&b| b == b'\r')
            .any(|line| has_tmux_send_prefix(line, cfg!(target_os = "macos")))
    {
        let (decoded, pane) = crate::tmuxcc::decode_tmux_input(buf);
        info.tmux_pane_id = pane;
        if decoded.len() < 2 {
            return info;
        }
        real_input = decoded.clone();
        owned = Some(decoded);
    }

    let mut detected = DragFilesInfo::default();
    let input: &[u8] = owned.as_deref().unwrap_or(buf);
    let result = detect_on_input(input, windows, &mut detected);
    if result.is_some() {
        return detected;
    }

    // Go rejects a "drop" that is really a paste of the clipboard contents.
    if (!detected.files.is_empty() || detected.prefix)
        && clipboard_text() == String::from_utf8_lossy(&real_input)
    {
        detected.files.clear();
        detected.prefix = false;
    }
    if !detected.files.is_empty() && !info.tmux_pane_id.is_empty() {
        detected.tmux_blocks = raw_input
            .iter()
            .filter(|&&b| b == b';' || b == b'\r')
            .count();
    }
    detected.tmux_pane_id = info.tmux_pane_id;
    detected
}

/// Returns the early-return case (paste markers) so the caller skips the
/// clipboard check, like Go's `return` inside that branch.
fn detect_on_input(buf: &[u8], windows: bool, info: &mut DragFilesInfo) -> Option<()> {
    let mut buf = buf;

    if buf.len() > 5 && contains(buf, b"\x1b[20") {
        let filtered = replace_all(buf, b"\x1b[200~", b"");
        let filtered = replace_all(&filtered, b"\x1b[201~", b"");
        if filtered.is_empty() {
            return Some(());
        }
        parse_platform(&filtered, info, windows);
        return Some(());
    }

    if buf[0] == b'\x10' {
        // for old warp terminal
        buf = &buf[1..];
        if buf.len() < 2 {
            return Some(());
        }
    }
    if buf[0] == 0x1b && buf.len() > 4 && buf[1] == b'i' && buf[2] == 0x10 {
        // for new warp terminal
        buf = &buf[3..];
    }

    parse_platform(buf, info, windows);
    None
}

/// Port of Go `hasTmuxSendPrefix`: does this tmux control mode line look like a
/// pasted path? Go only tries this on macOS, so `enabled` gates it.
pub fn has_tmux_send_prefix(buf: &[u8], enabled: bool) -> bool {
    if !enabled {
        return false;
    }
    let mut i = 0;
    let n = buf.len();
    let matches = |needle: &[u8], i: &mut usize| {
        if n - *i < needle.len() {
            return false;
        }
        if &buf[*i..*i + needle.len()] != needle {
            return false;
        }
        *i += needle.len();
        true
    };
    let skip_num = |i: &mut usize| {
        let start = *i;
        while *i < n && buf[*i].is_ascii_digit() {
            *i += 1;
        }
        *i > start
    };

    // `send -lt %N /`
    if matches(b"send -lt %", &mut i)
        && skip_num(&mut i)
        && matches(b" /", &mut i)
        && !matches(b"\r", &mut i)
    {
        return true;
    }

    i = 0;
    // `send -t %N 0x1b 0x5b; send -lt %N 200; send -t %N 0x7e; send -lt %N /`
    if !matches(b"send -t %", &mut i) || !skip_num(&mut i) || !matches(b" 0x1b 0x5b; ", &mut i) {
        return false;
    }
    if !matches(b"send -lt %", &mut i) || !skip_num(&mut i) || !matches(b" 200; ", &mut i) {
        return false;
    }
    if !matches(b"send -t %", &mut i) || !skip_num(&mut i) || !matches(b" 0x7e; ", &mut i) {
        return false;
    }
    if !matches(b"send -lt %", &mut i)
        || !skip_num(&mut i)
        || !matches(b" /", &mut i)
        || matches(b"\r", &mut i)
    {
        return false;
    }
    true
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
    let Some(paths) = unix_tokens(text) else {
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

/// Shell-split the dropped paths the way Go's `shlex.Split` does: `\r` and `\n`
/// are word separators (the `shlex` crate only treats spaces/tabs/newlines as
/// such, which used to leave a trailing `\r` on the path and reject the drop).
fn unix_tokens(text: &str) -> Option<Vec<String>> {
    let normalized = text.replace(['\r', '\n'], " ");
    let paths = shlex::split(&normalized)?;
    Some(
        paths
            .into_iter()
            .map(|path| path.trim().to_string())
            .filter(|path| !path.is_empty())
            .collect(),
    )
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

/// Port of `detectDragFilesOnWindows`: drive letter paths, MSYS `/c/...` input
/// and the Cygwin fallback through `cygpath`.
fn detect_drag_files_on_windows(buf: &[u8], info: &mut DragFilesInfo) {
    let text = String::from_utf8_lossy(buf);
    let rest = text.as_ref();

    // Go tries `cygpath` first for anything that starts with `/`.
    if ((rest.starts_with('\'') && rest[1..].starts_with('/')) || rest.starts_with('/'))
        && let Some(cygpath) = get_cygpath()
    {
        detect_drag_files_with_cygpath(&cygpath, rest, info);
        return;
    }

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

/// Port of Go `getCygpath`: `TRZSZ_CYGPATH` (test hook) wins, then
/// `cygpath.exe` next to our own executable. Go checks the parent process
/// directory; the difference only matters when launched from Cygwin itself.
fn get_cygpath() -> Option<String> {
    if let Some(path) = std::env::var_os("TRZSZ_CYGPATH") {
        let path = path.to_string_lossy().into_owned();
        return (!path.is_empty()).then_some(path);
    }
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join("cygpath.exe");
    candidate
        .is_file()
        .then(|| candidate.to_string_lossy().into_owned())
}

/// Port of Go `detectDragFilesWithCygpath`: shell-split, then `cygpath -w` per
/// token; any failure rejects the whole drop.
pub fn detect_drag_files_with_cygpath(cygpath: &str, text: &str, info: &mut DragFilesInfo) {
    let Some(paths) = shlex::split(text) else {
        return;
    };
    if paths.is_empty() {
        return;
    }
    for path in paths {
        let Ok(output) = std::process::Command::new(cygpath)
            .arg("-w")
            .arg(&path)
            .output()
        else {
            info.files.clear();
            return;
        };
        if !output.status.success() {
            info.files.clear();
            return;
        }
        let converted = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !detect_file_path(&converted, info) {
            info.files.clear();
            return;
        }
        info.prefix = true;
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

    /// Go `hasTmuxSendPrefix`: only macOS uses it, so `enabled` is explicit.
    #[test]
    fn tmux_send_prefix_is_recognised() {
        assert!(has_tmux_send_prefix(b"send -lt %3 /", true));
        assert!(has_tmux_send_prefix(
            b"send -t %3 0x1b 0x5b; send -lt %3 200; send -t %3 0x7e; send -lt %3 /",
            true
        ));
        assert!(!has_tmux_send_prefix(b"send -lt %3 /", false));
        assert!(!has_tmux_send_prefix(b"send -lt %3 /\r", true));
        assert!(!has_tmux_send_prefix(b"ls -la", true));
    }

    /// A drop that matches the clipboard is a paste, not a drag (Go compares
    /// `clipboard.ReadAll()` with the raw input).
    #[test]
    fn clipboard_paste_is_not_a_drop() {
        let file = temp_file("pasted.txt");
        let input = format!("{}\r", file.to_string_lossy());
        set_clipboard_reader(Box::new({
            let input = input.clone();
            move || input.clone()
        }));
        let info = detect_drag_files_with(input.as_bytes(), cfg!(windows));
        reset_clipboard_reader();
        assert!(info.files.is_empty(), "{info:?}");
        assert!(!info.prefix);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    /// Go's `shlex.Split` treats `\r` as a separator; the crate does not, so a
    /// dropped path used to keep its trailing `\r` and fail the metadata check.
    #[test]
    fn unix_tokens_drop_carriage_returns() {
        assert_eq!(
            unix_tokens("/tmp/dropped.txt\r\n"),
            Some(vec!["/tmp/dropped.txt".to_string()])
        );
        assert_eq!(
            unix_tokens("/tmp/a.txt\r/tmp/b.txt\r"),
            Some(vec!["/tmp/a.txt".to_string(), "/tmp/b.txt".to_string()])
        );
        // Quoted paths keep their spaces.
        assert_eq!(
            unix_tokens("'/tmp/with space.txt'\r"),
            Some(vec!["/tmp/with space.txt".to_string()])
        );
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

    /// The Cygwin fallback shells out to `cygpath -w`; a stub script stands in
    /// for the real binary so the conversion is testable off Cygwin. Windows is
    /// skipped: `Command` cannot execute a `.bat` stub without `cmd`.
    #[test]
    #[cfg_attr(windows, ignore = "a .bat stub needs cmd /c")]
    fn cygpath_stub_converts_and_rejects() {
        let file = temp_file("cyg.txt");
        let win_path = file.to_string_lossy().into_owned();
        let dir = file.parent().unwrap().to_path_buf();
        let stub = dir.join(if cfg!(windows) { "stub.bat" } else { "stub.sh" });
        let script = if cfg!(windows) {
            format!("@echo {win_path}")
        } else {
            format!("#!/bin/sh\necho '{win_path}'")
        };
        std::fs::write(&stub, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perm = std::fs::metadata(&stub).unwrap().permissions();
            perm.set_mode(0o755);
            std::fs::set_permissions(&stub, perm).unwrap();
        }

        let mut info = DragFilesInfo::default();
        detect_drag_files_with_cygpath(
            &stub.to_string_lossy(),
            "/cygdrive/c/Users/me/cyg.txt\r",
            &mut info,
        );
        assert_eq!(info.files, vec![win_path.clone()]);
        assert!(info.prefix);
        assert!(!info.has_dir);

        // A failing `cygpath` rejects the whole drop, like Go.
        let mut info = DragFilesInfo::default();
        detect_drag_files_with_cygpath(
            &dir.join("no-such-cygpath").to_string_lossy(),
            "/cygdrive/c/x\r",
            &mut info,
        );
        assert!(info.files.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
