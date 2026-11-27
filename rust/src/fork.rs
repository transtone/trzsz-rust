//! Port of the `-f/--fork` plumbing from `trzsz/comm.go` (`forkToBackground`,
//! `getSysProcAttr`) and `trzsz/transfer.go` (`switchToBackground`).
//!
//! The parent process re-executes itself with `TRZSZ-FORK-BACKGROUND=TRUE`,
//! forwards its stdin to the child and mirrors the child's stderr until the
//! child detaches its stdio — at that point the parent returns and the shell is
//! usable again while the transfer keeps running in the background.

use std::io::{Read, Write};
use std::process::{Command, Stdio};

use crate::proto::error::TrzszError;

/// Environment marker used to tell the child apart from its parent.
pub const FORK_ENV: &str = "TRZSZ-FORK-BACKGROUND";

/// Port of Go `forkToBackground`. Returns `true` in the parent, which should
/// then exit successfully.
pub fn fork_to_background() -> Result<bool, TrzszError> {
    if std::env::var(FORK_ENV).as_deref() == Ok("TRUE") {
        return Ok(false);
    }

    let exe = std::env::current_exe().map_err(|e| TrzszError::simple(e.to_string()))?;
    let mut command = Command::new(exe);
    command.args(std::env::args().skip(1));
    command.env(FORK_ENV, "TRUE");
    command.stdout(Stdio::inherit());
    command.stdin(Stdio::piped());
    command.stderr(Stdio::piped());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` is async-signal-safe and only detaches from the
        // controlling terminal.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }

    let mut child = command
        .spawn()
        .map_err(|e| TrzszError::simple(format!("fork start failed: {e}")))?;
    let mut child_stdin = child
        .stdin
        .take()
        .ok_or_else(|| TrzszError::simple("fork stdin pipe failed"))?;
    let mut child_stderr = child
        .stderr
        .take()
        .ok_or_else(|| TrzszError::simple("fork stderr pipe failed"))?;

    // Forward our stdin (the terminal / pty) to the child.
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 8192];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if child_stdin.write_all(&buf[..n]).is_err() {
                        return;
                    }
                    let _ = child_stdin.flush();
                }
            }
        }
    });

    // Mirror the child's stderr until it closes it (that is the "I am in the
    // background now" signal).
    let mut stderr = std::io::stderr();
    let mut buf = [0u8; 8192];
    loop {
        match child_stderr.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let _ = stderr.write_all(&buf[..n]);
                let _ = stderr.flush();
            }
        }
    }
    Ok(true)
}

/// Port of Go `switchToBackground`: release the terminal and let the parent
/// process return.
pub fn switch_to_background(message: &str) {
    // Only the re-executed child owns the pipes that the parent mirrors; never
    // close stdio anywhere else.
    if std::env::var(FORK_ENV).as_deref() != Ok("TRUE") {
        return;
    }
    close_stdin();
    std::thread::sleep(std::time::Duration::from_millis(500));

    // Go: resetTerm("Switch to transfer in background.", ignorable = true),
    // which prints nothing but refreshes the screen when possible.
    let _ = std::io::stdout().flush();
    let _ = message;
    close_stderr();
}

#[cfg(unix)]
fn close_stdin() {
    // SAFETY: closing fd 0 makes the input pump thread's read fail, which is
    // exactly what Go's `os.Stdin.Close()` achieves.
    unsafe {
        libc::close(0);
    }
}

#[cfg(windows)]
fn close_stdin() {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE};
    // SAFETY: closing the inherited stdin handle unblocks the reader thread.
    unsafe {
        let handle = GetStdHandle(STD_INPUT_HANDLE);
        if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
            CloseHandle(handle);
        }
    }
}

#[cfg(unix)]
fn close_stderr() {
    // SAFETY: closing fd 2 ends the parent's stderr mirror, like Go's
    // `os.Stderr.Close()`.
    unsafe {
        libc::close(2);
    }
}

#[cfg(windows)]
fn close_stderr() {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
    // SAFETY: closing the inherited stderr handle signals the parent.
    unsafe {
        let handle = GetStdHandle(STD_ERROR_HANDLE);
        if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
            CloseHandle(handle);
        }
    }
}
