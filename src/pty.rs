//! PTY plumbing for the `trzsz` wrapper (Go `pty_unix.go` / `pty_windows.go`).
//!
//! Unix uses `portable-pty` (a real pty: the reader gets EOF as soon as the
//! child exits). Windows uses `conpty` — the Rust port of the same library the
//! Go implementation links (`github.com/UserExistsError/conpty`) — because
//! ConPTY only closes its output pipe when the pseudoconsole is closed:
//! [`PtyControl::close`] does exactly that after the child exits.
//!
//! Both backends hide behind [`PtyControl`], which is what the wrapper needs
//! from another thread: resize, kill, wait for the exit code, and release the
//! pty so the output pump finishes.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use crate::proto::error::TrzszError;

#[cfg(unix)]
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

/// Everything the wrapper needs from a pty, callable from other threads.
pub trait PtyControl: Send + Sync {
    /// Port of Go `Resize` / `OnResize`.
    fn resize(&self, cols: u16, rows: u16);
    /// Port of Go `Terminate`.
    fn kill(&self);
    /// Port of Go `Wait`: block until the child exits, return its code.
    fn wait(&self) -> i32;
    /// Release the pty so a blocked reader sees EOF (ConPTY needs this).
    fn close(&self);
}

/// A spawned command connected through a pseudo terminal.
pub struct PtySession {
    control: Arc<dyn PtyControl>,
    reader: Option<Box<dyn Read + Send>>,
    writer: Option<Box<dyn Write + Send>>,
    columns: u16,
}

impl PtySession {
    /// Port of Go `spawn` (`pty_unix.go` / `pty_windows.go`).
    pub fn spawn(name: &str, args: &[String], cols: u16, rows: u16) -> Result<Self, TrzszError> {
        platform::spawn(name, args, cols, rows)
    }

    /// Hand out the pty output stream (single owner).
    pub fn take_reader(&mut self) -> Option<Box<dyn Read + Send>> {
        self.reader.take()
    }

    /// Hand out the pty input stream (single owner).
    pub fn take_writer(&mut self) -> Option<Box<dyn Write + Send>> {
        self.writer.take()
    }

    /// Port of Go `GetColumns`.
    pub fn columns(&self) -> u16 {
        self.columns
    }

    /// Handle usable from the resize poller and the signal handler.
    pub fn control(&self) -> Arc<dyn PtyControl> {
        Arc::clone(&self.control)
    }

    /// Port of Go `pty.Wait` (blocking; prefer [`Self::control`] from a thread).
    pub fn wait(&mut self) -> i32 {
        self.control.wait()
    }

    /// Port of Go `pty.Terminate`.
    pub fn kill(&mut self) {
        self.control.kill();
    }
}

#[cfg(unix)]
mod platform {
    use super::*;

    struct UnixControl {
        master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
        child: Arc<Mutex<Box<dyn Child + Send + Sync>>>,
    }

    impl PtyControl for UnixControl {
        fn resize(&self, cols: u16, rows: u16) {
            if let Ok(master) = self.master.lock()
                && let Some(master) = master.as_ref()
            {
                let _ = master.resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                });
            }
        }

        fn kill(&self) {
            if let Ok(mut child) = self.child.lock() {
                let _ = child.kill();
            }
        }

        fn wait(&self) -> i32 {
            let child = Arc::clone(&self.child);
            let mut child = child.lock().expect("pty child lock");
            match child.wait() {
                Ok(status) => status.exit_code() as i32,
                Err(_) => -1,
            }
        }

        fn close(&self) {
            if let Ok(mut master) = self.master.lock() {
                *master = None;
            }
        }
    }

    pub fn spawn(
        name: &str,
        args: &[String],
        cols: u16,
        rows: u16,
    ) -> Result<PtySession, TrzszError> {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| TrzszError::simple(format!("open pty failed: {e}")))?;

        let mut command = CommandBuilder::new(name);
        command.args(args);
        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|e| TrzszError::simple(format!("spawn pty failed: {e}")))?;
        drop(pair.slave);

        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| TrzszError::simple(format!("pty reader failed: {e}")))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| TrzszError::simple(format!("pty writer failed: {e}")))?;

        Ok(PtySession {
            control: Arc::new(UnixControl {
                master: Arc::new(Mutex::new(Some(pair.master))),
                child: Arc::new(Mutex::new(child)),
            }),
            reader: Some(reader),
            writer: Some(writer),
            columns: cols,
        })
    }
}

#[cfg(windows)]
mod platform {
    use super::*;

    use conpty::{Process, ProcessOptions};

    /// Same shape as Go's `safeConPty`: closing twice would crash ConPTY, and
    /// resizing after the close is a no-op.
    struct WindowsControl {
        process: Mutex<Option<Process>>,
        columns: Mutex<u16>,
    }

    impl PtyControl for WindowsControl {
        fn resize(&self, cols: u16, rows: u16) {
            if let Ok(mut guard) = self.process.lock()
                && let Some(process) = guard.as_mut()
            {
                let _ = process.resize(cols as i16, rows as i16);
                if let Ok(mut columns) = self.columns.lock() {
                    *columns = cols;
                }
            }
        }

        fn kill(&self) {
            if let Ok(mut guard) = self.process.lock()
                && let Some(process) = guard.as_mut()
            {
                let _ = process.exit(1);
            }
        }

        fn wait(&self) -> i32 {
            // `Process::wait` takes `&self`, so the lock only guards the Option.
            let guard = self.process.lock().expect("pty process lock");
            match guard.as_ref() {
                Some(process) => process.wait(None).map(|code| code as i32).unwrap_or(-1),
                None => -1,
            }
        }

        fn close(&self) {
            // Dropping the Process closes the pseudoconsole, which is what makes
            // the output reader return EOF (Go's `safeConPty.Close`).
            if let Ok(mut guard) = self.process.lock() {
                *guard = None;
            }
        }
    }

    pub fn spawn(
        name: &str,
        args: &[String],
        cols: u16,
        rows: u16,
    ) -> Result<PtySession, TrzszError> {
        let mut command = std::process::Command::new(name);
        command.args(args);

        let mut options = ProcessOptions::default();
        options.set_console_size(Some((cols as i16, rows as i16)));
        let mut process = options
            .spawn(command)
            .map_err(|e| TrzszError::simple(format!("spawn pty failed: {e}")))?;

        let reader = process
            .output()
            .map_err(|e| TrzszError::simple(format!("pty reader failed: {e}")))?;
        let writer = process
            .input()
            .map_err(|e| TrzszError::simple(format!("pty writer failed: {e}")))?;

        Ok(PtySession {
            control: Arc::new(WindowsControl {
                process: Mutex::new(Some(process)),
                columns: Mutex::new(cols),
            }),
            reader: Some(Box::new(reader)),
            writer: Some(Box::new(writer)),
            columns: cols,
        })
    }
}

/// Resize a pty from another thread.
pub fn resize(control: &Arc<dyn PtyControl>, cols: u16, rows: u16) {
    control.resize(cols, rows);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pump must finish once the child exits. On Windows this only works
    /// because `close()` releases the pseudoconsole; the portable-pty backend
    /// hung here (see RUST_PORT_PLAN.md §9).
    #[test]
    fn child_exit_ends_the_output_stream() {
        let (name, args) = if cfg!(windows) {
            ("cmd", vec!["/c".to_string(), "echo hi".to_string()])
        } else {
            ("sh", vec!["-c".to_string(), "echo hi".to_string()])
        };
        let mut session = PtySession::spawn(name, &args, 80, 24).expect("spawn pty");
        let mut reader = session.take_reader().expect("reader");
        let control = session.control();

        let watcher = std::thread::spawn(move || {
            let code = control.wait();
            control.close();
            code
        });

        let mut output = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => output.extend_from_slice(&buf[..n]),
            }
        }
        assert!(
            String::from_utf8_lossy(&output).contains("hi"),
            "output: {:?}",
            String::from_utf8_lossy(&output)
        );
        assert_eq!(watcher.join().unwrap(), 0);
    }

    #[test]
    fn exit_code_is_reported() {
        let (name, args) = if cfg!(windows) {
            ("cmd", vec!["/c".to_string(), "exit 7".to_string()])
        } else {
            ("sh", vec!["-c".to_string(), "exit 7".to_string()])
        };
        let session = PtySession::spawn(name, &args, 80, 24).expect("spawn pty");
        let control = session.control();
        assert_eq!(control.wait(), 7);
        control.close();
    }

    #[test]
    fn resize_before_and_after_close_is_safe() {
        let (name, args) = if cfg!(windows) {
            ("cmd", vec!["/c".to_string(), "echo hi".to_string()])
        } else {
            ("sh", vec!["-c".to_string(), "echo hi".to_string()])
        };
        let session = PtySession::spawn(name, &args, 80, 24).expect("spawn pty");
        let control = session.control();
        control.resize(120, 40);
        control.close();
        control.resize(100, 30);
        control.close();
    }
}
