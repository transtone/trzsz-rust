//! PTY plumbing for the `trzsz` wrapper (Go `pty_unix.go` / `pty_windows.go`).
//!
//! `portable-pty` gives us a unix pty and a Windows ConPTY behind one API.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::proto::error::TrzszError;

/// Handle used by the resize poller.
pub type MasterHandle = Arc<Mutex<Box<dyn MasterPty + Send>>>;

/// Handle used to terminate the child from another thread (Go's
/// `pty.Terminate` on SIGTERM).
pub type KillHandle = Arc<Mutex<Box<dyn Child + Send + Sync>>>;

/// A spawned command connected through a pseudo terminal.
pub struct PtySession {
    master: MasterHandle,
    child: KillHandle,
    reader: Option<Box<dyn Read + Send>>,
    writer: Option<Box<dyn Write + Send>>,
}

impl PtySession {
    /// Port of Go `spawn` (`pty_unix.go` / `pty_windows.go`).
    pub fn spawn(name: &str, args: &[String], cols: u16, rows: u16) -> Result<Self, TrzszError> {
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

        Ok(Self {
            master: Arc::new(Mutex::new(pair.master)),
            child: Arc::new(Mutex::new(child)),
            reader: Some(reader),
            writer: Some(writer),
        })
    }

    /// Port of Go `pty.Terminate`, callable from a signal handler.
    pub fn kill_handle(&self) -> KillHandle {
        Arc::clone(&self.child)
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
        self.master
            .lock()
            .ok()
            .and_then(|master| master.get_size().ok())
            .map(|size| size.cols)
            .unwrap_or(80)
    }

    /// Port of Go `OnResize`.
    pub fn master_handle(&self) -> MasterHandle {
        Arc::clone(&self.master)
    }

    /// Port of Go `pty.Wait`.
    pub fn wait(&mut self) -> i32 {
        let child = Arc::clone(&self.child);
        let mut child = child.lock().expect("pty child lock");
        match child.wait() {
            Ok(status) => status.exit_code() as i32,
            Err(_) => -1,
        }
    }

    /// Port of Go `pty.Terminate`.
    pub fn kill(&mut self) {
        let child = Arc::clone(&self.child);
        if let Ok(mut child) = child.lock() {
            let _ = child.kill();
        }
    }
}

/// Resize a pty from another thread.
pub fn resize(master: &MasterHandle, cols: u16, rows: u16) {
    if let Ok(master) = master.lock() {
        let _ = master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
    }
}
