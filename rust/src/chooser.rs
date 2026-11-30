//! Port of Go `filter.go`'s file pickers: `chooseDownloadPath` and
//! `chooseUploadPaths`.
//!
//! Go uses the `zenity` library, which drives native dialogs on macOS and
//! Windows and the `zenity` binary on Linux. The Rust port keeps the same
//! shape but shells out instead of linking a GUI toolkit:
//!
//! | platform | folder picker | file picker |
//! |---|---|---|
//! | Linux | `zenity --file-selection --directory` | `zenity --file-selection --multiple` |
//! | macOS | `osascript -e choose folder` | `osascript -e choose file` |
//! | Windows | PowerShell `FolderBrowserDialog` | PowerShell `OpenFileDialog` |
//!
//! `TRZSZ_DIALOG_CMD` overrides the whole command line (test hook, in the same
//! spirit as `TRZSZ_CYGPATH`). When no picker is available the callers keep
//! their old behaviour: the configured path, else the current directory.

/// Which picker to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialog {
    /// Go `chooseDownloadPath`: pick a directory to save into.
    DownloadDir,
    /// Go `chooseUploadPaths`: pick files (or directories with `-d`).
    UploadFiles { directory: bool },
}

/// Spelled out for the message shown when the picker cannot be shown.
pub fn dialog_title(dialog: Dialog) -> &'static str {
    match dialog {
        Dialog::DownloadDir => "Choose a folder to save file(s)",
        Dialog::UploadFiles { .. } => "Choose file(s) to upload",
    }
}

/// The command line for the current platform, `None` when nothing is usable.
pub fn dialog_argv(dialog: Dialog) -> Option<(String, Vec<String>)> {
    if let Some(custom) = std::env::var_os("TRZSZ_DIALOG_CMD") {
        let custom = custom.to_string_lossy().into_owned();
        let mut parts = custom.split_whitespace().map(str::to_string);
        let program = parts.next()?;
        return Some((program, parts.collect()));
    }

    if cfg!(target_os = "macos") {
        let script = match dialog {
            Dialog::DownloadDir => {
                "POSIX path of (choose folder with prompt \"Choose a folder to save file(s)\")"
                    .to_string()
            }
            Dialog::UploadFiles { directory } => {
                let kind = if directory { "folder" } else { "file" };
                format!(
                    "set xs to (choose {kind} with prompt \"Choose file(s) to upload\" with multiple selections allowed)\n\
                     set out to \"\"\n\
                     repeat with x in xs\n\
                     set out to out & POSIX path of x & linefeed\n\
                     end repeat\n\
                     return out"
                )
            }
        };
        return Some(("osascript".to_string(), vec!["-e".to_string(), script]));
    }

    if cfg!(windows) {
        let script = match dialog {
            Dialog::DownloadDir => "Add-Type -AssemblyName System.Windows.Forms; \
                 $d = New-Object System.Windows.Forms.FolderBrowserDialog; \
                 $d.Description = 'Choose a folder to save file(s)'; \
                 if ($d.ShowDialog() -eq 'OK') { $d.SelectedPath }"
                .to_string(),
            Dialog::UploadFiles { directory } => {
                let check = if directory {
                    "$d.CheckFileExists = $false; $d.ValidationConstraints = 'None';"
                } else {
                    "$d.Multiselect = $true;"
                };
                format!(
                    "Add-Type -AssemblyName System.Windows.Forms; \
                     $d = New-Object System.Windows.Forms.FolderBrowserDialog; \
                     if ('{directory}' -eq 'True') {{ $d.Description = 'Choose folder(s) to upload'; \
                     if ($d.ShowDialog() -eq 'OK') {{ $d.SelectedPath }} }} \
                     else {{ {check} $f = New-Object System.Windows.Forms.OpenFileDialog; \
                     if ($f.ShowDialog() -eq 'OK') {{ $f.FileNames }} }}"
                )
            }
        };
        return Some((
            "powershell".to_string(),
            vec![
                "-NoProfile".to_string(),
                "-STA".to_string(),
                "-Command".to_string(),
                script,
            ],
        ));
    }

    // Linux / BSD: zenity, like Go.
    let mut args: Vec<String> = vec![
        "--file-selection".to_string(),
        format!("--title={}", dialog_title(dialog)),
    ];
    match dialog {
        Dialog::DownloadDir => args.push("--directory".to_string()),
        Dialog::UploadFiles { directory } => {
            if directory {
                args.push("--directory".to_string());
            }
            args.push("--multiple".to_string());
            args.push("--separator=\n".to_string());
        }
    }
    Some(("zenity".to_string(), args))
}

/// Port of Go's handling of the picker output: one absolute path per line,
/// trailing separators and CRLF trimmed.
pub fn parse_paths(stdout: &str) -> Vec<String> {
    stdout
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Show the picker and return the chosen paths; `None` means cancelled or no
/// picker available.
///
/// A dialog only makes sense for an interactive user; when stdin is not a
/// terminal (scripts, CI, tests) the callers keep their non-interactive
/// fallback instead of blocking on a window nobody can see.
pub fn run_dialog(dialog: Dialog) -> Option<Vec<String>> {
    let overridden = std::env::var_os("TRZSZ_DIALOG_CMD").is_some();
    if !overridden && !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        return None;
    }
    let (program, args) = dialog_argv(dialog)?;
    let output = std::process::Command::new(&program).args(&args).output();
    let Ok(output) = output else {
        return None;
    };
    if !output.status.success() {
        // zenity exits 1 when the user cancels.
        return None;
    }
    let paths = parse_paths(&String::from_utf8_lossy(&output.stdout));
    if paths.is_empty() { None } else { Some(paths) }
}

/// Port of Go `chooseDownloadPath`: the first pick, or `None` when cancelled.
pub fn choose_download_dir() -> Option<String> {
    run_dialog(Dialog::DownloadDir).and_then(|paths| paths.into_iter().next())
}

/// Port of Go `chooseUploadPaths`.
pub fn choose_upload_paths(directory: bool) -> Option<Vec<String>> {
    run_dialog(Dialog::UploadFiles { directory })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_one_path_per_line() {
        assert_eq!(
            parse_paths("/tmp/a\n/tmp/b\r\n\n"),
            vec!["/tmp/a".to_string(), "/tmp/b".to_string()]
        );
        assert!(parse_paths("  \n\r\n").is_empty());
    }

    /// The test hook replaces the whole command line, so the parsing and the
    /// process plumbing are covered without a GUI.
    #[test]
    fn runs_the_overridden_command() {
        let (program, args) = if cfg!(windows) {
            (
                "cmd",
                vec!["/c".to_string(), "echo C:\\picked\\file.txt".to_string()],
            )
        } else {
            (
                "sh",
                vec!["-c".to_string(), "echo /picked/file.txt".to_string()],
            )
        };
        let command_line = format!("{program} {}", args.join(" "));
        // SAFETY: single-threaded test, and the variable is removed right after.
        unsafe { std::env::set_var("TRZSZ_DIALOG_CMD", &command_line) };
        let chosen = run_dialog(Dialog::DownloadDir);
        unsafe { std::env::remove_var("TRZSZ_DIALOG_CMD") };
        let chosen = chosen.expect("dialog output");
        assert!(chosen[0].contains("picked"), "{chosen:?}");
    }

    #[test]
    fn missing_picker_is_not_an_error() {
        // SAFETY: single-threaded test, and the variable is removed right after.
        unsafe { std::env::set_var("TRZSZ_DIALOG_CMD", "definitely-not-a-real-picker") };
        let chosen = run_dialog(Dialog::DownloadDir);
        unsafe { std::env::remove_var("TRZSZ_DIALOG_CMD") };
        assert!(chosen.is_none());
    }

    #[test]
    fn platform_argv_is_shaped_per_platform() {
        // SAFETY: single-threaded test, and the variable is removed right after.
        unsafe { std::env::remove_var("TRZSZ_DIALOG_CMD") };
        let (program, args) = dialog_argv(Dialog::UploadFiles { directory: true }).expect("argv");
        if cfg!(windows) {
            assert_eq!(program, "powershell");
        } else if cfg!(target_os = "macos") {
            assert_eq!(program, "osascript");
        } else {
            assert_eq!(program, "zenity");
            assert!(args.iter().any(|arg| arg == "--directory"));
            assert!(args.iter().any(|arg| arg == "--multiple"));
        }
    }
}
