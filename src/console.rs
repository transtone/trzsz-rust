//! Port of the console half of `pty_windows.go` / `pty_unix.go` and
//! `comm.go`: `setupVirtualTerminal`, `setupConsoleOutput`,
//! `getTerminalColumns` and the `cleanupOnExit` stack.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

type Cleanup = Box<dyn FnOnce() + Send>;

static ON_EXIT: Mutex<Vec<Cleanup>> = Mutex::new(Vec::new());

/// Set once `setup_console_output` entered the alternate screen (Windows only).
static ALT_SCREEN: AtomicBool = AtomicBool::new(false);

/// Whether this process was the one that entered the alternate screen.
///
/// Only the standalone `trz` / `tsz` binaries do (`setup_console_output`). The
/// library path (tssh's filter) never does, so it must not emit `?1049l` on the
/// way out: in zellij that pops an alternate screen nobody pushed and the pane
/// stops repainting until the next keypress.
pub fn alt_screen_entered() -> bool {
    ALT_SCREEN.load(Ordering::SeqCst)
}

/// Port of Go `onExitFuncs = append(...)`: run in reverse on exit.
pub fn push_on_exit<F: FnOnce() + Send + 'static>(func: F) {
    if let Ok(mut funcs) = ON_EXIT.lock() {
        funcs.push(Box::new(func));
    }
}

/// Port of Go `cleanupOnExit`.
pub fn cleanup_on_exit() {
    let funcs = ON_EXIT.lock().map(|mut funcs| std::mem::take(&mut *funcs));
    if let Ok(funcs) = funcs {
        for func in funcs.into_iter().rev() {
            func();
        }
    }
}

/// Port of Go `getTerminalColumns`: `stty size` on stdin, 0 when unknown.
pub fn get_terminal_columns() -> u16 {
    let output = std::process::Command::new("stty")
        .arg("size")
        .stdin(std::process::Stdio::inherit())
        .output();
    let Ok(output) = output else {
        return 0;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut tokens = text.split_whitespace();
    match (tokens.next(), tokens.next(), tokens.next()) {
        (Some(_rows), Some(cols), None) => cols.parse().unwrap_or(0),
        _ => 0,
    }
}

/// Port of Go `setupVirtualTerminal`: a no-op off Windows.
pub fn setup_virtual_terminal() -> std::io::Result<()> {
    platform::setup_virtual_terminal()
}

/// Port of Go `setupConsoleOutput`: a no-op off Windows.
pub fn setup_console_output() {
    platform::setup_console_output()
}

#[cfg(not(windows))]
mod platform {
    pub fn setup_virtual_terminal() -> std::io::Result<()> {
        Ok(())
    }

    pub fn setup_console_output() {}
}

#[cfg(windows)]
mod platform {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        DISABLE_NEWLINE_AUTO_RETURN, ENABLE_VIRTUAL_TERMINAL_INPUT,
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleCP, GetConsoleMode, GetConsoleOutputCP,
        GetConsoleScreenBufferInfo, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        SetConsoleCP, SetConsoleMode, SetConsoleOutputCP,
    };

    pub fn setup_virtual_terminal() -> std::io::Result<()> {
        unsafe {
            let in_handle = GetStdHandle(STD_INPUT_HANDLE);
            let out_handle = GetStdHandle(STD_OUTPUT_HANDLE);
            if in_handle == INVALID_HANDLE_VALUE || out_handle == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }

            let mut in_mode = 0u32;
            if GetConsoleMode(in_handle, &mut in_mode) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let in_raw = in_handle as usize;
            super::push_on_exit(move || {
                SetConsoleMode(in_raw as _, in_mode);
            });
            if SetConsoleMode(in_handle, in_mode | ENABLE_VIRTUAL_TERMINAL_INPUT) == 0 {
                return Err(std::io::Error::last_os_error());
            }

            let mut out_mode = 0u32;
            if GetConsoleMode(out_handle, &mut out_mode) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let out_raw = out_handle as usize;
            super::push_on_exit(move || {
                SetConsoleMode(out_raw as _, out_mode);
            });
            if SetConsoleMode(
                out_handle,
                out_mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN,
            ) == 0
            {
                return Err(std::io::Error::last_os_error());
            }

            // Set the code page to UTF-8 and restore it on exit.
            let in_cp = GetConsoleCP();
            let out_cp = GetConsoleOutputCP();
            SetConsoleCP(65001);
            SetConsoleOutputCP(65001);
            super::push_on_exit(move || {
                SetConsoleCP(in_cp);
                SetConsoleOutputCP(out_cp);
            });
        }
        Ok(())
    }

    /// Window size in columns / rows, Go `getConsoleSize`.
    fn console_size() -> Option<(usize, usize)> {
        unsafe {
            let handle = GetStdHandle(STD_OUTPUT_HANDLE);
            if handle == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut info = std::mem::zeroed();
            if GetConsoleScreenBufferInfo(handle, &mut info) == 0 {
                return None;
            }
            let cols = (info.srWindow.Right - info.srWindow.Left + 1) as usize;
            let rows = (info.srWindow.Bottom - info.srWindow.Top + 1) as usize;
            Some((cols, rows))
        }
    }

    const LOGO: [&str; 5] = [
        "ooooooooooooo  ooooooooo.   oooooooooooo  .oooooo..o  oooooooooooo",
        "8'   888   '8  `888   `Y88. d'''''''d888' d8P'    `Y8  d'''''''d888'",
        "     888       888ooo88P'        .888P     Y88bo.             .888P  ",
        "     888       888`88b.         d888'       `'Y8888o.        d888'   ",
        "    o888o     o888o  o888o   .888d888d88P   d888d88P'     .888d888d88P",
    ];

    /// Port of Go `setupConsoleOutput`: alternate screen plus a centred logo.
    pub fn setup_console_output() {
        use std::io::Write;

        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(b"\x1b[?1049h\x1b[H\x1b[2J");
        crate::console::ALT_SCREEN.store(true, std::sync::atomic::Ordering::SeqCst);
        let Some((width, height)) = console_size() else {
            let _ = stdout.flush();
            return;
        };
        let logo_width = LOGO[0].chars().count();
        if width <= logo_width || height <= LOGO.len() + 2 {
            let _ = stdout.flush();
            return;
        }
        let pad = " ".repeat((width - logo_width) / 2);
        for line in LOGO {
            let _ = write!(stdout, "{pad}{line}\r\n");
        }
        let _ = stdout.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn on_exit_runs_in_reverse_order() {
        static ORDER: AtomicUsize = AtomicUsize::new(0);
        static LOG: Mutex<Vec<usize>> = Mutex::new(Vec::new());

        push_on_exit(|| {
            LOG.lock()
                .unwrap()
                .push(ORDER.fetch_add(1, Ordering::SeqCst));
        });
        push_on_exit(|| {
            LOG.lock()
                .unwrap()
                .push(ORDER.fetch_add(1, Ordering::SeqCst));
        });
        cleanup_on_exit();
        let log = LOG.lock().unwrap().clone();
        // Last pushed runs first, so it is the one that sees 0.
        assert_eq!(log, vec![0, 1]);
    }
}
