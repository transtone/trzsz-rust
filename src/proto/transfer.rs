//! Port of `trzsz/transfer.go` (protocol handshake, line protocol, file transfer).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::archive::{RecvTarget, SendSource};
use super::buffer::TrzszBuffer;
use super::control::TransferControl;
use super::encoding::{decode_string, encode_bytes};
use super::error::TrzszError;
use super::escape::{EscapeTable, escape_data, escape_pair_to_chars, unescape_data};
use super::source_file::SourceFile;
use super::version::TrzszVersion;

/// `kProtocolVersion2` ..= `kProtocolVersion4` in Go.
pub const PROTOCOL_VERSION2: i32 = 2;
pub const PROTOCOL_VERSION3: i32 = 3;
pub const PROTOCOL_VERSION4: i32 = 4;
pub const PROTOCOL_VERSION: i32 = PROTOCOL_VERSION4;

const LAST_CHUNK_TIME_COUNT: usize = 10;

/// Reported in `transferAction.lang`, see `trzsz/transfer.go:581`.
pub const LANG: &str = "rs";

/// Port of Go `windowsEnvironment` / `SetAffectedByWindows`: the platform
/// quirks (newline `"!\n"`, VT100 line reader, no binary mode) can be turned
/// off, which is what the Go tests do to behave like Linux everywhere.
static AFFECTED_BY_WINDOWS: AtomicBool = AtomicBool::new(cfg!(windows));

/// Port of Go `SetAffectedByWindows`.
pub fn set_affected_by_windows(affected: bool) {
    AFFECTED_BY_WINDOWS.store(affected, Ordering::SeqCst);
}

/// Whether the Windows wire quirks apply to this process.
pub fn affected_by_windows() -> bool {
    AFFECTED_BY_WINDOWS.load(Ordering::SeqCst)
}

/// Port of Go `transferAction`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferAction {
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub confirm: bool,
    #[serde(default = "default_newline")]
    pub newline: String,
    #[serde(default)]
    pub protocol: i32,
    #[serde(default = "default_true", rename = "binary")]
    pub support_binary: bool,
    #[serde(default, rename = "support_dir")]
    pub support_directory: bool,
    #[serde(default, rename = "tunnel")]
    pub tunnel_connected: bool,
    #[serde(default, rename = "fork")]
    pub support_fork: bool,
    #[serde(default, rename = "tmuxcc")]
    pub tmux_integration: bool,
}

fn default_newline() -> String {
    "\n".to_string()
}
fn default_true() -> bool {
    true
}

impl Default for TransferAction {
    fn default() -> Self {
        Self {
            lang: String::new(),
            version: String::new(),
            confirm: false,
            newline: default_newline(),
            protocol: 0,
            support_binary: true,
            support_directory: false,
            tunnel_connected: false,
            support_fork: false,
            tmux_integration: false,
        }
    }
}

/// Port of Go `transferConfig`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferConfig {
    #[serde(default)]
    pub quiet: bool,
    #[serde(default)]
    pub binary: bool,
    #[serde(default)]
    pub directory: bool,
    #[serde(default)]
    pub overwrite: bool,
    #[serde(default)]
    pub timeout: i64,
    #[serde(default = "default_newline")]
    pub newline: String,
    #[serde(default)]
    pub protocol: i32,
    #[serde(default, rename = "bufsize")]
    pub max_buf_size: i64,
    #[serde(default, rename = "escape_chars")]
    pub escape_table: Option<EscapeTable>,
    #[serde(default, rename = "tmux_pane_width")]
    pub tmux_pane_columns: i32,
    #[serde(default, rename = "tmux_output_junk")]
    pub tmux_output_junk: bool,
    #[serde(default)]
    pub compress: i32,
    #[serde(default)]
    pub fork: bool,
    #[serde(default, rename = "client_files")]
    pub client_files: Vec<String>,
}

/// Patch used to apply a `CFG` payload onto an existing config, the way Go's
/// `json.Unmarshal` only touches the fields present in the JSON (so a missing
/// `newline` keeps the current one, e.g. `"!\n"` on Windows).
#[derive(Debug, Default, Deserialize)]
struct TransferConfigPatch {
    #[serde(default)]
    quiet: Option<bool>,
    #[serde(default)]
    binary: Option<bool>,
    #[serde(default)]
    directory: Option<bool>,
    #[serde(default)]
    overwrite: Option<bool>,
    #[serde(default)]
    timeout: Option<i64>,
    #[serde(default)]
    newline: Option<String>,
    #[serde(default)]
    protocol: Option<i32>,
    #[serde(default, rename = "bufsize")]
    max_buf_size: Option<i64>,
    #[serde(default, rename = "escape_chars")]
    escape_table: Option<EscapeTable>,
    #[serde(default, rename = "tmux_pane_width")]
    tmux_pane_columns: Option<i32>,
    #[serde(default, rename = "tmux_output_junk")]
    tmux_output_junk: Option<bool>,
    #[serde(default)]
    compress: Option<i32>,
    #[serde(default)]
    fork: Option<bool>,
    #[serde(default, rename = "client_files")]
    client_files: Option<Vec<String>>,
}

impl TransferConfig {
    /// Port of Go's `json.Unmarshal(cfgStr, &t.transferConfig)`.
    fn apply_json(&mut self, json: &str) -> Result<(), TrzszError> {
        let patch: TransferConfigPatch = serde_json::from_str(json)
            .map_err(|e| TrzszError::simple(format!("Invalid config: {e}")))?;
        macro_rules! apply {
            ($($field:ident),* $(,)?) => {
                $(if let Some(value) = patch.$field { self.$field = value; })*
            };
        }
        apply!(
            quiet,
            binary,
            directory,
            overwrite,
            timeout,
            newline,
            protocol,
            max_buf_size,
            tmux_pane_columns,
            tmux_output_junk,
            compress,
            fork,
            client_files,
        );
        if let Some(escape_table) = patch.escape_table {
            self.escape_table = Some(escape_table);
        }
        Ok(())
    }
}

impl Default for TransferConfig {
    fn default() -> Self {
        Self {
            quiet: false,
            binary: false,
            directory: false,
            overwrite: false,
            timeout: 20,
            newline: default_newline(),
            protocol: 0,
            max_buf_size: 10 * 1024 * 1024,
            escape_table: None,
            tmux_pane_columns: 0,
            tmux_output_junk: false,
            compress: 0,
            fork: false,
            client_files: Vec::new(),
        }
    }
}

/// Port of Go `newTransfer` plus the subset of `trzszTransfer` used by the CLIs.
pub struct Transfer {
    pub(crate) buffer: TrzszBuffer,
    pub(crate) writer: Box<dyn Write + Send>,
    /// Shared with the signal thread, the wrapper's input pump and library
    /// callers (Go's atomics on `trzszTransfer`).
    pub(crate) control: std::sync::Arc<TransferControl>,
    pub(crate) last_input_time: AtomicI64,
    pub(crate) last_chunk_times: [Duration; LAST_CHUNK_TIME_COUNT],
    pub(crate) last_chunk_time_idx: usize,
    pub(crate) config: TransferConfig,
    pub(crate) windows_protocol: bool,
    pub(crate) term_reseted: bool,
    /// Restores the terminal (leaves raw mode) before the final message, like
    /// Go's `term.Restore(t.stdinState)` inside `resetTerm`.
    pub(crate) term_restore: Option<Box<dyn Fn() + Send + Sync>>,
    pub(crate) tunnel_connected: bool,
    pub(crate) tunnel_rx: Option<crossbeam_channel::Receiver<std::net::TcpStream>>,
    pub(crate) tunnel_stream: Option<std::net::TcpStream>,
    pub(crate) progress: Option<Box<dyn Progress>>,
    /// Live terminal width shared with the progress bar (set by the filter).
    pub(crate) progress_columns: Option<crate::progress::ColumnsHandle>,
    /// tmux control mode pane (`%3`); empty outside `tmux -CC`.
    pub(crate) tmux_pane_id: String,
    pub(crate) tmux_output_buf: std::sync::Mutex<Vec<u8>>,
    pub(crate) tmux_begin_buf: std::sync::Mutex<Option<Vec<u8>>>,
    /// `send` commands awaiting a `%begin/%end` ack.
    pub(crate) tmux_pending_acks: std::sync::atomic::AtomicUsize,
    pub(crate) prompt_ask_stop: bool,
    #[allow(dead_code)] // read by the P2 resume path (Go `sendPrefixHash`)
    pub(crate) file_name_map: HashMap<usize, String>,
    pub(crate) created_files: Vec<PathBuf>,
}

impl Transfer {
    pub fn new(writer: Box<dyn Write + Send>) -> Self {
        let buffer = TrzszBuffer::new();
        let control = std::sync::Arc::new(TransferControl::new(&buffer));
        Self {
            buffer,
            writer,
            control,
            last_input_time: AtomicI64::new(now_millis()),
            last_chunk_times: [Duration::ZERO; LAST_CHUNK_TIME_COUNT],
            last_chunk_time_idx: 0,
            config: TransferConfig::default(),
            windows_protocol: false,
            term_reseted: false,
            term_restore: None,
            tunnel_connected: false,
            tunnel_rx: None,
            tunnel_stream: None,
            progress: None,
            progress_columns: None,
            tmux_pane_id: String::new(),
            tmux_output_buf: std::sync::Mutex::new(Vec::new()),
            tmux_begin_buf: std::sync::Mutex::new(None),
            tmux_pending_acks: std::sync::atomic::AtomicUsize::new(0),
            prompt_ask_stop: true,
            file_name_map: HashMap::new(),
            created_files: Vec::new(),
        }
    }

    pub fn new_with_config(writer: Box<dyn Write + Send>, config: TransferConfig) -> Self {
        let mut transfer = Self::new(writer);
        transfer.config = config;
        transfer
    }

    /// Build a transfer around an existing buffer, so that two transfers can be
    /// wired into each other (the buffer's sender is the peer's writer).
    pub fn new_with_buffer(buffer: TrzszBuffer, writer: Box<dyn Write + Send>) -> Self {
        let mut transfer = Self::new(writer);
        transfer.buffer = buffer;
        transfer
    }

    /// Feed this transfer's input from another thread.
    pub fn buffer_sender(&self) -> crossbeam_channel::Sender<Vec<u8>> {
        self.buffer.sender()
    }

    /// Port of Go `getHelloConstant`.
    fn hello_constants(unique_id: &str, port: u16) -> (String, String) {
        let uid = if unique_id.len() > 2 {
            &unique_id[..unique_id.len() - 2]
        } else {
            unique_id
        };
        (
            format!("::TRZSZ::CLIENT::HELLO::{uid}:{port}"),
            format!("::TRZSZ::SERVER::HELLO::{uid}:{port}"),
        )
    }

    /// Port of Go `listenForTunnel`.
    pub fn listen_for_tunnel() -> Option<(std::net::TcpListener, u16)> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").ok()?;
        let port = listener.local_addr().ok()?.port();
        Some((listener, port))
    }

    /// Port of Go `acceptOnTunnel`: accept a peer in the background and hand the
    /// stream back to `recv_action` through a channel.
    pub fn accept_on_tunnel(
        &mut self,
        listener: std::net::TcpListener,
        unique_id: &str,
        port: u16,
    ) {
        let (client_hello, server_hello) = Self::hello_constants(unique_id, port);
        let (tx, rx) = crossbeam_channel::bounded::<std::net::TcpStream>(1);
        self.tunnel_rx = Some(rx);
        let sender = self.buffer.sender();

        std::thread::spawn(move || {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(_) => return,
            };
            crate::filter::debug_log("tunnel: accepted");
            let mut buf = [0u8; 100];
            let n = match stream.read(&mut buf) {
                Ok(n) => n,
                Err(_) => return,
            };
            if String::from_utf8_lossy(&buf[..n]) != client_hello {
                crate::filter::debug_log(&format!(
                    "tunnel: bad hello {:?} != {client_hello:?}",
                    String::from_utf8_lossy(&buf[..n])
                ));
                return;
            }
            if stream.write_all(server_hello.as_bytes()).is_err() {
                crate::filter::debug_log("tunnel: hello write failed");
                return;
            }
            crate::filter::debug_log("tunnel: handshake done");
            // Protocol lines already travel over the tunnel while `recv_action`
            // is still reading (the peer sends `ACT` through it), so pump the
            // input right away.
            if let Ok(reader) = stream.try_clone() {
                spawn_tunnel_reader(reader, sender);
            }
            let _ = tx.send(stream);
            // The listener is dropped here, like Go closing it after the swap.
        });
    }

    /// Port of Go `connectToTunnel`, bounded by Go's one second budget.
    pub fn connect_to_tunnel<F>(&mut self, connector: F, unique_id: &str, port: u16)
    where
        F: FnOnce(u16) -> Option<std::net::TcpStream> + Send + 'static,
    {
        let (client_hello, server_hello) = Self::hello_constants(unique_id, port);
        let (tx, rx) = crossbeam_channel::bounded::<Option<std::net::TcpStream>>(1);

        std::thread::spawn(move || {
            let Some(mut stream) = connector(port) else {
                let _ = tx.send(None);
                return;
            };
            let mut connected = false;
            if stream.write_all(client_hello.as_bytes()).is_ok() {
                let mut buf = [0u8; 100];
                if let Ok(n) = stream.read(&mut buf)
                    && String::from_utf8_lossy(&buf[..n]) == server_hello
                {
                    connected = true;
                }
            }
            if connected && tx.send(Some(stream)).is_err() {
                // Nobody listened in time; drop the stream.
            }
        });

        // The budget is not Go's one second: the connector opens an ssh
        // `direct-tcpip` channel here, which costs a round trip of its own, and
        // a slow link then fails the tunnel even though it was available. The
        // terminal is not byte-transparent inside a multiplexer, so a spurious
        // failure there means no transfer at all.
        if let Ok(Some(stream)) = rx.recv_timeout(Duration::from_secs(3)) {
            self.tunnel_connected = true;
            if self.attach_tunnel(stream).is_err() {
                self.tunnel_connected = false;
            }
        }
    }

    /// Swap the transfer onto a tunnel stream and pump its input.
    fn attach_tunnel(&mut self, stream: std::net::TcpStream) -> Result<(), TrzszError> {
        let reader = stream
            .try_clone()
            .map_err(|e| TrzszError::simple(e.to_string()))?;
        self.set_tunnel_writer(stream)?;
        spawn_tunnel_reader(reader, self.buffer.sender());
        Ok(())
    }

    /// Swap only the writer: the reader is already pumping into the buffer.
    ///
    /// Go starts `wrapTransferInput` once, at handshake time (
    /// `acceptOnTunnel` / `connectToTunnel`), and `recvAction` merely does
    /// `t.writer = *t.tunnelConn`. Starting a second reader here splits the
    /// stream between two threads and corrupts the protocol order.
    fn set_tunnel_writer(&mut self, stream: std::net::TcpStream) -> Result<(), TrzszError> {
        self.tunnel_stream = Some(
            stream
                .try_clone()
                .map_err(|e| TrzszError::simple(e.to_string()))?,
        );
        self.writer = Box::new(stream);
        Ok(())
    }

    /// Port of Go `cleanup`: the tunnel is closed one second later, so final
    /// packets are not dropped.
    pub fn cleanup(&mut self) {
        if let Some(stream) = self.tunnel_stream.take() {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(1));
                drop(stream);
            });
        }
    }

    pub fn tunnel_connected(&self) -> bool {
        self.tunnel_connected
    }

    /// Install the progress renderer (Go passes a `progressCallback` around).
    pub fn set_progress(&mut self, progress: Box<dyn Progress>) {
        self.progress = Some(progress);
        self.apply_progress_columns_handle();
    }

    /// Restore the terminal (leave raw mode) right before the final message.
    pub fn set_term_restore<F: Fn() + Send + Sync + 'static>(&mut self, restore: F) {
        self.term_restore = Some(Box::new(restore));
    }

    /// Share the terminal width with whatever progress bar is installed, so a
    /// resize is picked up on the next repaint.
    pub fn set_progress_columns_handle(&mut self, handle: crate::progress::ColumnsHandle) {
        self.progress_columns = Some(handle);
        self.apply_progress_columns_handle();
    }

    fn apply_progress_columns_handle(&mut self) {
        if let (Some(progress), Some(handle)) =
            (self.progress.as_mut(), self.progress_columns.clone())
        {
            progress.attach_columns_handle(handle);
        }
    }

    pub fn clear_progress(&mut self) {
        self.progress = None;
    }

    /// Clear the progress bar's row. The server's final message normally does
    /// it, and that message can be swallowed while the client is winding down,
    /// which left a 100% bar on screen for an otherwise finished transfer.
    pub fn erase_progress(&mut self) {
        if let Some(progress) = self.progress.as_mut() {
            progress.erase_line();
        }
    }

    pub fn progress_mut(&mut self) -> Option<&mut Box<dyn Progress>> {
        self.progress.as_mut()
    }

    /// Port of Go `pauseTransferringFiles`.
    pub fn pause_transferring_files(&self) {
        self.control.pause();
    }

    /// Port of Go `resumeTransferringFiles`.
    pub fn resume_transferring_files(&self) {
        if self.control.resume() {
            self.buffer.set_new_timeout(self.get_new_timeout());
        }
    }

    pub fn is_pausing(&self) -> bool {
        self.control.is_pausing()
    }

    pub fn pause_idx(&self) -> u32 {
        self.control.pause_idx()
    }

    /// Handle shared with the signal thread, the wrapper input pump and
    /// library callers (Go's atomics on `trzszTransfer`).
    pub fn control(&self) -> std::sync::Arc<TransferControl> {
        std::sync::Arc::clone(&self.control)
    }

    /// Lets another thread pause / resume an in-flight transfer.
    pub fn pause_handle(&self) -> std::sync::Arc<TransferControl> {
        self.control()
    }

    /// Lets a signal handler stop an in-flight transfer.
    pub fn stop_handle(&self) -> std::sync::Arc<TransferControl> {
        self.control()
    }

    /// Port of Go `checkStopAndPause`: while paused, tell the peer that we are
    /// paused (the `TYPE:=` line) so it keeps waiting instead of timing out.
    pub(crate) fn check_stop_and_pause(&mut self, typ: &str) -> Result<(), TrzszError> {
        if self.config.protocol >= PROTOCOL_VERSION3 {
            while self.control.is_pausing() {
                self.check_stop()?;
                let line = format!("#{typ}:={}", self.config.newline);
                self.write_all(line.as_bytes())?;
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        self.check_stop()
    }

    /// Port of Go `serverExit`.
    pub fn server_exit(&mut self, msg: &str) {
        self.clean_input(Duration::from_millis(500));
        self.reset_term(msg, false);
    }

    /// Port of Go `serverError`.
    pub fn server_error(&mut self, err: &TrzszError) {
        let clean_timeout = self.control.clean_timeout();
        self.clean_input(clean_timeout);
        if err.is_remote_exit() || err.is_remote_fail() {
            self.server_exit(&err.to_string());
            return;
        }
        let typ = if err.is_trace_back() { "FAIL" } else { "fail" };
        let _ = self.send_string(typ, &err.to_string());
        self.server_exit(&err.to_string());
    }

    /// Port of Go `resetTerm` (without the Windows console dance).
    /// Port of Go `resetTerm`.
    ///
    /// The first call leaves raw mode first: without that, `\n` is not turned
    /// into `\r\n` by the tty and the final message staircases (and the shell
    /// prompt lands on the same line). Go also appends `\r\n` and re-shows the
    /// cursor, which the progress bar hid.
    fn reset_term(&mut self, msg: &str, ignorable: bool) {
        let msg = msg.replace("\r\n", "\n");
        if self.term_reseted {
            if !ignorable {
                let msg = msg.replace('\n', "\x1b[K\r\n");
                print!("\x1b[s\x1b[H\x1b[42;30m{msg}\x1b[K\x1b[0m\x1b[u");
                let _ = std::io::stdout().flush();
            }
            return;
        }
        self.term_reseted = true;
        if let Some(restore) = self.term_restore.take() {
            restore();
        }
        // Go's branch here is `isRunningOnWindows()`, and its whole point is to
        // leave the alternate screen that the standalone `trz`/`tsz` entered at
        // startup. The library path (tssh's filter) never enters it: writing
        // `?1049l` there made zellij pop a screen nobody pushed, after which the
        // pane stopped repainting until the next keypress (and the remote text
        // only appeared after a few keystrokes). So only do it when this process
        // was the one that entered.
        let entered_console = crate::console::alt_screen_entered();
        let msg = if cfg!(windows) && !entered_console {
            // No alt-screen branch means no CRLF conversion from
            // `term_reset_output`, and this console runs without
            // DISABLE_NEWLINE_AUTO_RETURN being set by us.
            msg.replace('\n', "\r\n")
        } else {
            msg
        };
        print!("{}", term_reset_output(&msg, entered_console));
        let _ = std::io::stdout().flush();
        if self.config.tmux_output_junk {
            crate::tmux::tmux_refresh_client();
        }
    }

    pub fn config(&self) -> &TransferConfig {
        &self.config
    }

    pub fn buffer(&self) -> &TrzszBuffer {
        &self.buffer
    }

    /// Mutable buffer access, for tests and single threaded callers.
    pub fn buffer_mut(&mut self) -> &mut TrzszBuffer {
        &mut self.buffer
    }

    /// `send` commands still waiting for a `%begin/%end` ack.
    pub fn tmux_pending_acks(&self) -> usize {
        self.tmux_pending_acks.load(Ordering::SeqCst)
    }

    /// Port of Go `addReceivedData` (without tunnel / tmux).
    pub fn add_received_data(&self, buf: Vec<u8>) {
        if buf.is_empty() {
            return;
        }
        if !self.tmux_pane_id.is_empty() {
            self.handle_tmux_output(&buf);
            return;
        }
        if self.tunnel_connected {
            let _ = crate::tracelog::write_log(&buf, "ignout");
            return;
        }
        let _ = crate::tracelog::write_log(&buf, "rcvbuf");
        if !self.control.is_stopped() {
            self.buffer.add_buffer(buf);
        }
        self.last_input_time.store(now_millis(), Ordering::SeqCst);
    }

    /// Port of Go `stopTransferringFiles`.
    pub fn stop_transferring_files(&mut self, stop_and_delete: bool) {
        let mut max_chunk_time = Duration::ZERO;
        for chunk_time in self.last_chunk_times {
            max_chunk_time = max_chunk_time.max(chunk_time);
        }
        self.control.stop(stop_and_delete, max_chunk_time);
    }

    /// Port of Go `checkStop`.
    pub fn check_stop(&self) -> Result<(), TrzszError> {
        self.control.check_stop()
    }

    /// Port of Go `setLastChunkTime`.
    pub(crate) fn set_last_chunk_time(&mut self, chunk_time: Duration) {
        self.last_chunk_times[self.last_chunk_time_idx] = chunk_time;
        self.last_chunk_time_idx += 1;
        if self.last_chunk_time_idx >= LAST_CHUNK_TIME_COUNT {
            self.last_chunk_time_idx = 0;
        }
    }

    /// Port of Go `cleanInput`.
    pub fn clean_input(&self, timeout: Duration) {
        self.control.mark_stopped();
        self.last_input_time.store(now_millis(), Ordering::SeqCst);
        let begin = now_millis();
        let timeout_ms = timeout.as_millis() as i64;
        loop {
            let sleep = timeout_ms - (now_millis() - begin);
            if sleep <= 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(sleep as u64));
        }
    }

    /// Port of Go `writeAll`.
    pub fn write_all(&mut self, buf: &[u8]) -> Result<(), TrzszError> {
        crate::filter::debug_log(&format!(
            "write {} bytes (tunnel={}): {:?}",
            buf.len(),
            self.tunnel_connected,
            String::from_utf8_lossy(&buf[..buf.len().min(60)])
        ));
        // In tmux control mode the bytes travel as `send` commands (Go
        // `tmuxccWriteAll`), unless a tunnel bypasses tmux.
        if !self.tmux_pane_id.is_empty() && !self.tunnel_connected {
            let pane_id = self.tmux_pane_id.clone();
            return self.tmuxcc_write_all(buf, &pane_id);
        }
        let buf = crate::tracelog::write_log(buf, "tosvr");
        super::encoding::write_all(&mut self.writer, &buf)
    }

    /// Sets the tmux control mode pane id (`%3`); empty disables the framing.
    pub fn set_tmux_pane_id(&mut self, pane_id: impl Into<String>) {
        self.tmux_pane_id = pane_id.into();
    }

    /// Port of Go `tmuxccWriteAll`: split into literal / hex `send` commands.
    pub fn tmuxcc_write_all(&mut self, data: &[u8], pane_id: &str) -> Result<(), TrzszError> {
        if data.is_empty() {
            return Ok(());
        }
        for keys in crate::tmuxcc::split_send_keys(data) {
            let cmd = crate::tmuxcc::format_send_keys(&format!("{pane_id} "), &keys);
            let cmd = crate::tracelog::write_log(&cmd, "ttosvr");
            self.tmux_pending_acks.fetch_add(1, Ordering::SeqCst);
            super::encoding::write_all(&mut self.writer, &cmd)?;
        }
        Ok(())
    }

    /// Port of Go `handleTmuxOutput`: split lines, then classify each frame.
    pub fn handle_tmux_output(&self, buf: &[u8]) {
        let _ = crate::tracelog::write_log(buf, "rctout");
        let mut data = {
            let mut pending = self.tmux_output_buf.lock().expect("tmux buffer lock");
            let mut data = std::mem::take(&mut *pending);
            data.extend_from_slice(buf);
            data
        };

        while let Some(pos) = data.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = data.drain(..=pos).collect();
            let line = line.strip_suffix(b"\n").unwrap_or(&line);
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            self.tmuxcc_server_output(line);
        }
        *self.tmux_output_buf.lock().expect("tmux buffer lock") = data;
    }

    /// Port of Go `tmuxccServerOutput`.
    fn tmuxcc_server_output(&self, line: &[u8]) {
        use crate::tmuxcc::OutputFrame;

        match crate::tmuxcc::classify_output_line(line, &self.tmux_pane_id) {
            OutputFrame::Begin(frame) => {
                *self.tmux_begin_buf.lock().expect("tmux begin lock") = Some(frame);
            }
            OutputFrame::End(frame) => {
                let has_begin = self
                    .tmux_begin_buf
                    .lock()
                    .map(|begin| begin.is_some())
                    .unwrap_or(false);
                // Go checks the ack before clearing `tmuxBeginBuffer`.
                if has_begin && self.is_ack_for_transfer(&frame) {
                    *self.tmux_begin_buf.lock().expect("tmux begin lock") = None;
                    return;
                }
                let begin = self.tmux_begin_buf.lock().expect("tmux begin lock").take();
                let mut data = begin.unwrap_or_default();
                if !data.is_empty() {
                    data.push(b'\n');
                }
                data.extend_from_slice(&frame);
                data.push(b'\n');
                let data = crate::tracelog::write_log(&data, "totcli");
                let _ = std::io::stdout().write_all(&data);
                let _ = std::io::stdout().flush();
            }
            OutputFrame::Data(chunk) => {
                if self.control.is_stopped() {
                    return;
                }
                let _ = crate::tracelog::write_log(&chunk, "rctbuf");
                self.buffer.add_buffer(chunk);
                self.last_input_time.store(now_millis(), Ordering::SeqCst);
            }
            OutputFrame::Other => {
                if line.is_empty() {
                    return;
                }
                let mut data = line.to_vec();
                data.push(b'\n');
                let data = crate::tracelog::write_log(&data, "totcli");
                let _ = std::io::stdout().write_all(&data);
                let _ = std::io::stdout().flush();
            }
        }
    }

    /// Port of Go `isAckForTransfer`: the `%end` flag bit 0 marks a client input
    /// ack, and only acks we are waiting for count.
    fn is_ack_for_transfer(&self, frame: &[u8]) -> bool {
        let parts: Vec<&[u8]> = frame
            .split(|&b| b == b' ')
            .filter(|p| !p.is_empty())
            .collect();
        let flag = match parts.len() {
            3 => 1u64,
            n if n > 3 => match std::str::from_utf8(parts[3])
                .ok()
                .and_then(|text| text.parse::<u64>().ok())
            {
                Some(flag) => flag,
                None => return false,
            },
            _ => return false,
        };
        if flag & 1 == 0 {
            return false;
        }
        self.tmux_pending_acks
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |acks| {
                (acks > 0).then(|| acks - 1)
            })
            .is_ok()
    }

    /// Port of Go `sendLine`: `#<typ>:<buf><newline>`.
    pub fn send_line(&mut self, typ: &str, buf: &str) -> Result<(), TrzszError> {
        let line = format!("#{typ}:{buf}{}", self.config.newline);
        self.write_all(line.as_bytes())
    }

    /// Port of Go `recvLine` (without tunnel / tmux control mode).
    pub fn recv_line(
        &mut self,
        expect_type: &str,
        mut may_has_junk: bool,
        timeout: Option<Duration>,
    ) -> Result<Vec<u8>, TrzszError> {
        self.check_stop()?;
        crate::filter::debug_log(&format!(
            "recv_line: waiting for #{expect_type} (affected={} win_proto={} junk={may_has_junk})",
            affected_by_windows(),
            self.windows_protocol
        ));
        if affected_by_windows() || self.windows_protocol {
            let mut line = match self.buffer.read_line_on_windows(timeout) {
                Ok(line) => line,
                Err(err) => {
                    self.check_stop()?;
                    return Err(err);
                }
            };
            let needle = format!("#{expect_type}:");
            if let Some(idx) = last_index(&line, needle.as_bytes()) {
                line = line[idx..].to_vec();
            } else if let Some(idx) = line.iter().rposition(|&b| b == b'#')
                && idx > 0
            {
                line = line[idx..].to_vec();
            }
            return Ok(line);
        }

        if self.config.tmux_output_junk {
            may_has_junk = true;
        }

        let mut line = match self.buffer.read_line(may_has_junk, timeout) {
            Ok(line) => line,
            Err(err) => {
                self.check_stop()?;
                return Err(err);
            }
        };
        crate::filter::debug_log(&format!(
            "recv_line #{expect_type}: {} bytes: {:?}",
            line.len(),
            String::from_utf8_lossy(&line)
        ));

        if may_has_junk {
            let needle = format!("#{expect_type}:");
            if let Some(idx) = last_index(&line, needle.as_bytes()) {
                line = line[idx..].to_vec();
            } else if let Some(idx) = line.iter().rposition(|&b| b == b'#')
                && idx > 0
            {
                line = line[idx..].to_vec();
            }
            line = strip_tmux_status_line(line.clone());
        }

        Ok(line)
    }

    /// Port of Go `recvCheck`.
    pub fn recv_check(
        &mut self,
        expect_type: &str,
        may_has_junk: bool,
        timeout: Option<Duration>,
    ) -> Result<String, TrzszError> {
        let line = self.recv_line(expect_type, may_has_junk, timeout)?;
        let Some(idx) = line.iter().position(|&b| b == b':') else {
            return Err(TrzszError::new(encode_bytes(&line), "colon", true));
        };
        if idx < 1 {
            return Err(TrzszError::new(encode_bytes(&line), "colon", true));
        }
        let typ = String::from_utf8_lossy(&line[1..idx]).into_owned();
        let buf = String::from_utf8_lossy(&line[idx + 1..]).into_owned();
        crate::filter::debug_log(&format!(
            "recv #{typ}: {} bytes (expect {expect_type})",
            buf.len()
        ));
        if typ != expect_type {
            return Err(TrzszError::new(buf, typ, true));
        }
        // Line endings can arrive with leftover junk from the peer's terminal
        // (a CR from a CRLF translation, or the `!` of the Windows protocol).
        // None of the payloads is allowed to contain them, so trim and report.
        let trimmed = buf.trim_end_matches(['\r', '!']);
        if trimmed.len() != buf.len() {
            crate::filter::debug_log(&format!(
                "trimmed trailing junk from #{typ}: {:?}",
                &buf[trimmed.len()..]
            ));
            return Ok(trimmed.to_string());
        }
        Ok(buf)
    }

    pub fn send_integer(&mut self, typ: &str, val: i64) -> Result<(), TrzszError> {
        self.send_line(typ, &val.to_string())
    }

    pub fn recv_integer(
        &mut self,
        typ: &str,
        may_has_junk: bool,
        timeout: Option<Duration>,
    ) -> Result<i64, TrzszError> {
        let buf = self.recv_check(typ, may_has_junk, timeout)?;
        buf.parse::<i64>()
            .map_err(|e| TrzszError::simple(format!("Parse int from {buf} error: {e}")))
    }

    pub fn check_integer(
        &mut self,
        expect: i64,
        timeout: Option<Duration>,
    ) -> Result<(), TrzszError> {
        let result = self.recv_integer("SUCC", false, timeout)?;
        if result != expect {
            return Err(TrzszError::new(
                format!("Integer check [{result}] <> [{expect}]"),
                "",
                true,
            ));
        }
        Ok(())
    }

    pub fn send_string(&mut self, typ: &str, s: &str) -> Result<(), TrzszError> {
        self.send_line(typ, &encode_bytes(s.as_bytes()))
    }

    pub fn recv_string(
        &mut self,
        typ: &str,
        may_has_junk: bool,
        timeout: Option<Duration>,
    ) -> Result<String, TrzszError> {
        let buf = self.recv_check(typ, may_has_junk, timeout)?;
        let bytes = decode_string(&buf)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub fn send_binary(&mut self, typ: &str, buf: &[u8]) -> Result<(), TrzszError> {
        self.send_line(typ, &encode_bytes(buf))
    }

    pub fn recv_binary(
        &mut self,
        typ: &str,
        may_has_junk: bool,
        timeout: Option<Duration>,
    ) -> Result<Vec<u8>, TrzszError> {
        let buf = self.recv_check(typ, may_has_junk, timeout)?;
        decode_string(&buf)
    }

    pub fn check_binary(
        &mut self,
        expect: &[u8],
        timeout: Option<Duration>,
    ) -> Result<(), TrzszError> {
        let result = self.recv_binary("SUCC", false, timeout)?;
        if result != expect {
            return Err(TrzszError::new(
                format!(
                    "Binary check [{}] <> [{}]",
                    String::from_utf8_lossy(&result),
                    String::from_utf8_lossy(expect)
                ),
                "",
                true,
            ));
        }
        Ok(())
    }

    /// Port of Go `sendData` (protocol < 3 path, single chunk).
    pub fn send_data(&mut self, data: &[u8]) -> Result<(), TrzszError> {
        self.check_stop()?;
        if !self.config.binary {
            return self.send_binary("DATA", data);
        }
        let buf = escape_data(data, self.config.escape_table.as_ref());
        self.write_all(format!("#DATA:{}\n", buf.len()).as_bytes())?;
        self.write_all(&buf)
    }

    /// Port of Go `getNewTimeout`.
    pub fn get_new_timeout(&self) -> Option<Duration> {
        if self.config.timeout > 0 {
            Some(Duration::from_secs(self.config.timeout as u64))
        } else {
            None
        }
    }

    /// Go `TrzszTransfer.Timeout` as set by the caller (`trz --timeout`, tssh's
    /// filter): the deadline used *before* the server's `CFG` arrives, where the
    /// ported code previously had none and waited forever.
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.config.timeout = timeout.as_secs() as i64;
    }

    /// Port of Go `recvData` (protocol < 3 path).
    pub fn recv_data(&mut self) -> Result<Vec<u8>, TrzszError> {
        let timeout = self.get_new_timeout();
        if !self.config.binary {
            return self.recv_binary("DATA", false, timeout);
        }
        let size = self.recv_integer("DATA", false, timeout)?;
        let data = match self.buffer.read_binary(size as usize, timeout) {
            Ok(data) => data,
            Err(err) => {
                self.check_stop()?;
                return Err(err);
            }
        };
        let (buf, remaining) = unescape_data(&data, self.config.escape_table.as_ref())?;
        if !remaining.is_empty() {
            return Err(TrzszError::simple(format!(
                "Unescape has bytes remaining: {remaining:?}"
            )));
        }
        Ok(buf)
    }

    /// Port of Go `sendAction`.
    pub fn send_action(
        &mut self,
        confirm: bool,
        server_version: Option<&TrzszVersion>,
        remote_is_windows: bool,
    ) -> Result<(), TrzszError> {
        let mut protocol = PROTOCOL_VERSION;
        if let Some(server_version) = server_version
            && server_version.compare(&TrzszVersion::new(1, 1, 3)) <= std::cmp::Ordering::Equal
            && server_version.compare(&TrzszVersion::new(1, 1, 0)) >= std::cmp::Ordering::Equal
        {
            protocol = PROTOCOL_VERSION2; // compatible with older versions
        }
        let mut action = TransferAction {
            lang: LANG.to_string(),
            version: crate::version::VERSION.to_string(),
            confirm,
            newline: default_newline(),
            protocol,
            support_binary: true,
            support_directory: true,
            tunnel_connected: false,
            support_fork: false,
            tmux_integration: false,
        };

        let mut newline = action.newline.clone();
        if affected_by_windows() || remote_is_windows {
            newline = "!\n".to_string();
            action.newline = newline.clone();
            action.support_binary = false;
        }
        if self.tunnel_connected {
            action.tunnel_connected = true;
            action.support_fork = true;
            // The tunnel is binary safe, so it does not need the Windows
            // newline dance.
            action.newline = default_newline();
            action.support_binary = true;
        }

        let act_str =
            serde_json::to_string(&action).map_err(|e| TrzszError::simple(e.to_string()))?;
        if remote_is_windows {
            self.windows_protocol = true;
            self.config.newline = newline;
        }
        self.send_string("ACT", &act_str)?;
        if self.tunnel_connected {
            self.config.newline = default_newline();
        }
        Ok(())
    }

    /// Port of Go `recvAction`.
    pub fn recv_action(&mut self) -> Result<TransferAction, TrzszError> {
        let act_str = self.recv_string("ACT", true, None)?;
        let action: TransferAction = serde_json::from_str(&act_str)
            .map_err(|e| TrzszError::simple(format!("Invalid action: {e}")))?;
        if action.tunnel_connected {
            self.tunnel_connected = true;
            crate::filter::debug_log("tunnel: ACT says connected, taking the stream");
            let stream = self
                .tunnel_rx
                .take()
                .and_then(|rx| rx.recv_timeout(Duration::from_secs(2)).ok())
                .ok_or_else(|| TrzszError::simple("The tunnel connection is nil"))?;
            // `accept_on_tunnel` already pumps this stream into the buffer.
            self.set_tunnel_writer(stream)?;
            crate::filter::debug_log("tunnel: writer switched");
        }
        self.config.newline = action.newline.clone();
        if self.tunnel_connected {
            self.config.newline = default_newline();
        }
        Ok(action)
    }

    /// Port of Go `sendConfig`.
    pub fn send_config(
        &mut self,
        action: &TransferAction,
        options: &SendConfigOptions,
    ) -> Result<(), TrzszError> {
        let mut cfg = serde_json::Map::new();
        cfg.insert("lang".into(), LANG.into());
        if options.quiet {
            cfg.insert("quiet".into(), true.into());
        }
        if action.tunnel_connected {
            cfg.insert("binary".into(), true.into());
            if options.fork {
                cfg.insert("fork".into(), true.into());
                cfg.insert("quiet".into(), true.into());
            }
        } else if options.binary {
            cfg.insert("binary".into(), true.into());
            let escape_chars: Vec<[String; 2]> = options
                .escape_chars
                .iter()
                .map(|&pair| escape_pair_to_chars(pair))
                .collect();
            cfg.insert(
                "escape_chars".into(),
                serde_json::to_value(escape_chars)
                    .map_err(|e| TrzszError::simple(e.to_string()))?,
            );
        }
        if options.directory {
            cfg.insert("directory".into(), true.into());
        }
        cfg.insert("bufsize".into(), options.bufsize.into());
        cfg.insert("timeout".into(), options.timeout.into());
        if options.overwrite {
            cfg.insert("overwrite".into(), true.into());
        }
        if action.protocol > 0 {
            cfg.insert(
                "protocol".into(),
                action.protocol.min(PROTOCOL_VERSION).into(),
            );
        }
        if options.compress != 0 {
            cfg.insert("compress".into(), options.compress.into());
        }
        if !options.client_files.is_empty() {
            cfg.insert(
                "client_files".into(),
                serde_json::to_value(&options.client_files)
                    .map_err(|e| TrzszError::simple(e.to_string()))?,
            );
        }
        let cfg_str = serde_json::to_string(&cfg).map_err(|e| TrzszError::simple(e.to_string()))?;
        self.config.apply_json(&cfg_str)?;
        self.send_string("CFG", &cfg_str)
    }

    /// Port of Go `recvConfig`.
    pub fn recv_config(&mut self) -> Result<TransferConfig, TrzszError> {
        let cfg_str = self.recv_string("CFG", true, self.get_new_timeout())?;
        self.config.apply_json(&cfg_str)?;
        if self.config.fork {
            crate::fork::switch_to_background("Switch to transfer in background.");
        }
        Ok(self.config.clone())
    }

    /// Port of Go `clientExit`.
    pub fn client_exit(&mut self, msg: &str) -> Result<(), TrzszError> {
        self.send_string("EXIT", msg)
    }

    /// Port of Go `recvExit`.
    pub fn recv_exit(&mut self) -> Result<String, TrzszError> {
        self.recv_string("EXIT", false, self.get_new_timeout())
    }

    /// Port of Go `deleteCreatedFiles`.
    pub fn delete_created_files(&self) -> Vec<String> {
        let mut deleted = Vec::new();
        for path in &self.created_files {
            if !path.exists() {
                continue;
            }
            if std::fs::remove_dir_all(path).is_ok() {
                deleted.push(path.display().to_string());
            }
        }
        deleted
    }

    /// Port of Go `sendFileNum`.
    pub fn send_file_num(&mut self, num: i64) -> Result<(), TrzszError> {
        self.send_integer("NUM", num)?;
        self.check_integer(num, self.get_new_timeout())?;
        if let Some(progress) = self.progress.as_mut() {
            progress.on_num(num);
        }
        Ok(())
    }

    /// Port of Go `recvFileNum`.
    pub fn recv_file_num(&mut self) -> Result<i64, TrzszError> {
        let num = self.recv_integer("NUM", false, self.get_new_timeout())?;
        self.send_integer("SUCC", num)?;
        if let Some(progress) = self.progress.as_mut() {
            progress.on_num(num);
        }
        Ok(num)
    }

    /// Port of Go `sendFileSize`.
    pub fn send_file_size(&mut self, size: i64) -> Result<(), TrzszError> {
        self.send_integer("SIZE", size)?;
        self.check_integer(size, self.get_new_timeout())?;
        if let Some(progress) = self.progress.as_mut() {
            progress.on_size(size);
        }
        Ok(())
    }

    /// Port of Go `recvFileSize`.
    pub fn recv_file_size(&mut self) -> Result<i64, TrzszError> {
        let size = self.recv_integer("SIZE", false, self.get_new_timeout())?;
        self.send_integer("SUCC", size)?;
        if let Some(progress) = self.progress.as_mut() {
            progress.on_size(size);
        }
        Ok(size)
    }

    /// Port of Go `sendFileMD5`.
    pub fn send_file_md5(&mut self, digest: &[u8]) -> Result<(), TrzszError> {
        self.send_binary("MD5", digest)?;
        self.check_binary(digest, self.get_new_timeout())?;
        if let Some(progress) = self.progress.as_mut() {
            progress.on_done();
        }
        Ok(())
    }

    /// Port of Go `recvFileMD5`.
    pub fn recv_file_md5(&mut self, digest: &[u8]) -> Result<(), TrzszError> {
        let expect_digest = self.recv_binary("MD5", false, self.get_new_timeout())?;
        if digest != expect_digest.as_slice() {
            return Err(TrzszError::simple("Check MD5 failed"));
        }
        self.send_binary("SUCC", digest)?;
        if let Some(progress) = self.progress.as_mut() {
            progress.on_done();
        }
        Ok(())
    }

    /// Port of Go `sendFileName` (protocol < 3).
    pub fn send_file_name(&mut self, src_file: &mut SourceFile) -> Result<String, TrzszError> {
        let name = if self.config.directory {
            src_file.marshal()?
        } else {
            src_file.get_file_name()
        };
        self.send_string("NAME", &name)?;
        let remote = self.recv_string("SUCC", false, self.get_new_timeout())?;
        let display = src_file.get_file_name();
        if let Some(progress) = self.progress.as_mut() {
            progress.on_name(&display);
        }
        Ok(remote)
    }

    /// Port of Go `recvFileName` (protocol < 3).
    pub fn recv_file_name(
        &mut self,
        path: &Path,
    ) -> Result<(Option<RecvTarget>, String), TrzszError> {
        let file_name = self.recv_string("NAME", false, self.get_new_timeout())?;
        let (file, local_name) = if self.config.directory {
            let src_file = SourceFile::unmarshal(&file_name)?;
            let (target, name) = self.create_target(path, &src_file, true)?;
            (target, name)
        } else {
            let (file, local_name) = self.create_file(path, &file_name, true, None)?;
            (file.map(RecvTarget::File), local_name)
        };
        self.send_string("SUCC", &local_name)?;
        if let Some(progress) = self.progress.as_mut() {
            progress.on_name(&local_name);
        }
        Ok((file, local_name))
    }

    /// Shared tail of `recvFile*Name`: build the sink for an incoming entry.
    pub(crate) fn create_target(
        &mut self,
        path: &Path,
        src_file: &SourceFile,
        truncate: bool,
    ) -> Result<(Option<RecvTarget>, String), TrzszError> {
        match self.create_dir_or_file(path, src_file, truncate)? {
            Created::File(file) => Ok((Some(RecvTarget::File(file)), src_file.get_file_name())),
            Created::Dir => Ok((None, src_file.get_file_name())),
            Created::Archive { full_path, name } => {
                let _ = full_path;
                Ok((
                    Some(RecvTarget::Archive {
                        dest_path: path.to_path_buf(),
                        buf: Vec::new(),
                        file: None,
                        left: 0,
                    }),
                    name,
                ))
            }
        }
    }

    /// Port of Go `sendFiles`.
    pub fn send_files(
        &mut self,
        source_files: &mut [SourceFile],
    ) -> Result<Vec<String>, TrzszError> {
        let files = crate::proto::archive::archive_source_files(
            source_files,
            self.config.overwrite,
            self.config.protocol,
        );
        self.send_file_num(files.len() as i64)?;
        let mut remote_names: Vec<String> = Vec::new();
        for src_file in &files {
            let (mut source, remote_name, size) = if self.config.protocol >= PROTOCOL_VERSION3 {
                self.send_file_name_v3(src_file)?
            } else {
                let remote_name = self.send_file_name(&mut src_file.clone())?;
                let file = std::fs::File::open(&src_file.abs_path).map_err(|e| {
                    TrzszError::simple(format!("Open [{}] error: {e}", src_file.abs_path.display()))
                })?;
                (SendSource::File(file), remote_name, src_file.size)
            };
            if !remote_names.contains(&remote_name) {
                remote_names.push(remote_name);
            }
            self.send_file_size(size)?;
            let digest = if self.config.protocol >= PROTOCOL_VERSION2 {
                self.send_file_data_v2(&mut source, size)?
            } else {
                self.send_file_data_legacy(&mut source, size)?
            };
            self.send_file_md5(&digest)?;
        }
        Ok(remote_names)
    }

    /// Port of Go `recvFiles`.
    pub fn recv_files(&mut self, path: &Path) -> Result<Vec<String>, TrzszError> {
        let num = self.recv_file_num()?;
        let mut local_names: Vec<String> = Vec::new();
        for _ in 0..num {
            let (target, local_name) = if self.config.protocol >= PROTOCOL_VERSION3 {
                self.recv_file_name_v3(path)?
            } else {
                self.recv_file_name(path)?
            };
            if !local_names.contains(&local_name) {
                local_names.push(local_name.clone());
            }
            let Some(mut target) = target else {
                continue;
            };
            let size = self.recv_file_size()?;
            let digest = if self.config.protocol >= PROTOCOL_VERSION2 {
                self.recv_file_data_v2(&mut target, size)?
            } else {
                self.recv_file_data_legacy(&mut target, size)?
            };
            self.recv_file_md5(&digest)?;
        }
        Ok(local_names)
    }

    /// Port of Go `doCreateFile`.
    pub fn do_create_file(
        &mut self,
        path: &Path,
        truncate: bool,
        perm: Option<u32>,
    ) -> Result<std::fs::File, TrzszError> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        if truncate {
            options.truncate(true);
        }
        #[cfg(unix)]
        if let Some(perm) = perm {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(perm | 0o600);
        }
        #[cfg(not(unix))]
        let _ = perm;

        match options.open(path) {
            Ok(file) => {
                self.created_files.push(path.to_path_buf());
                Ok(file)
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Err(TrzszError::simple(
                format!("No permission to write: {}", path.display()),
            )),
            Err(e) if e.kind() == std::io::ErrorKind::IsADirectory => Err(TrzszError::simple(
                format!("Is a directory: {}", path.display()),
            )),
            Err(e) => Err(TrzszError::simple(format!(
                "Create file [{}] failed: {e}",
                path.display()
            ))),
        }
    }

    /// Port of Go `createFile`.
    pub fn create_file(
        &mut self,
        path: &Path,
        file_name: &str,
        truncate: bool,
        perm: Option<u32>,
    ) -> Result<(Option<std::fs::File>, String), TrzszError> {
        let local_name = if self.config.overwrite {
            file_name.to_string()
        } else {
            super::source_file::get_new_name(path, file_name)?
        };
        let file = self.do_create_file(&path.join(&local_name), truncate, perm)?;
        Ok((Some(file), local_name))
    }
    /// Port of Go `doCreateDirectory`.
    pub fn do_create_directory(
        &mut self,
        path: &Path,
        perm: Option<u32>,
    ) -> Result<(), TrzszError> {
        if path.exists() {
            if !path.is_dir() {
                return Err(TrzszError::simple(format!(
                    "Not a directory: {}",
                    path.display()
                )));
            }
            return Ok(());
        }
        create_dir_all_dir(path, perm)
            .map_err(|e| TrzszError::simple(format!("Create directory failed: {e}")))?;
        self.created_files.push(path.to_path_buf());
        Ok(())
    }

    /// Port of Go `createDirOrFile`.
    pub fn create_dir_or_file(
        &mut self,
        dest_path: &Path,
        src_file: &SourceFile,
        truncate: bool,
    ) -> Result<Created, TrzszError> {
        let first = src_file.rel_path.first().cloned().unwrap_or_default();
        let local_name = if self.config.overwrite {
            first
        } else if let Some(name) = self.file_name_map.get(&src_file.path_id) {
            name.clone()
        } else {
            let name = super::source_file::get_new_name(dest_path, &first)?;
            self.file_name_map.insert(src_file.path_id, name.clone());
            name
        };

        let full_path = if src_file.rel_path.len() > 1 {
            let mut dir = dest_path.join(&local_name);
            for part in &src_file.rel_path[1..src_file.rel_path.len() - 1] {
                dir.push(part);
            }
            self.do_create_directory(&dir, src_file.perm)?;
            dir.join(src_file.get_file_name())
        } else {
            dest_path.join(&local_name)
        };

        if src_file.archive {
            self.do_create_directory(&full_path, src_file.perm)?;
            return Ok(Created::Archive {
                full_path,
                name: local_name,
            });
        }
        if src_file.is_dir {
            self.do_create_directory(&full_path, src_file.perm)?;
            return Ok(Created::Dir);
        }
        let file = self.do_create_file(&full_path, truncate, src_file.perm)?;
        Ok(Created::File(file))
    }
}

/// What the client writes to its own terminal once a transfer ends: attributes
/// off, autowrap on, cursor visible, and the backarrow key back to `0x7f`
/// (DECBKM) so a multiplexer does not read a later Backspace as its `Ctrl-h`.
///
/// The keyboard protocol flags are cleared as well (`CSI < 1 u` pops, `CSI = 0 ;
/// 1 u` sets none): the remote fish/zellij enables the kitty protocol with `CSI >
/// 1 u`, which travels straight through to the local terminal, and without this
/// the terminal keeps encoding every `Ctrl`/`Alt` key as `CSI 117;5u` after the
/// transfer — literal text to the local shell once tssh is gone. Terminals
/// without the protocol ignore both.
pub const CLIENT_TERM_RESTORE: &[u8] = b"\x1b[0m\x1b[?7h\x1b[?25h\x1b[?67l\x1b[<1u\x1b[=0;1u";

/// Port of Go `resetTerm`'s first-call output: leave the alternate screen (or
/// Windows console), print the message, end the line and show the cursor again
/// (the progress bar hid it).
pub fn term_reset_output(msg: &str, windows: bool) -> String {
    if windows {
        format!(
            "\x1b[H\x1b[2J\x1b[?1049l{}\r\n\x1b[?25h",
            msg.replace('\n', "\r\n")
        )
    } else {
        format!("\x1b[u\x1b[0J{msg}\r\n\x1b[?25h")
    }
}

/// Result of `create_dir_or_file`.
pub enum Created {
    File(std::fs::File),
    Dir,
    Archive { full_path: PathBuf, name: String },
}

#[cfg(unix)]
fn create_dir_all_dir(path: &Path, perm: Option<u32>) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    if let Some(perm) = perm {
        builder.mode(perm | 0o700);
    }
    builder.create(path)
}

#[cfg(not(unix))]
fn create_dir_all_dir(path: &Path, _perm: Option<u32>) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}
#[derive(Debug, Clone, Default)]
pub struct SendConfigOptions {
    pub quiet: bool,
    pub binary: bool,
    pub directory: bool,
    pub overwrite: bool,
    pub fork: bool,
    pub bufsize: i64,
    pub timeout: i64,
    pub compress: i32,
    pub escape_chars: Vec<[u8; 2]>,
    pub client_files: Vec<String>,
}

/// Pump a tunnel stream into a transfer's input buffer.
fn spawn_tunnel_reader(
    mut reader: std::net::TcpStream,
    sender: crossbeam_channel::Sender<Vec<u8>>,
) {
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    crate::filter::debug_log(&format!("tunnel reader: {n} bytes"));
                    if sender.send(buf[..n].to_vec()).is_err() {
                        return;
                    }
                }
            }
        }
    });
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn last_index(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (0..=haystack.len() - needle.len())
        .rev()
        .find(|&i| &haystack[i..i + needle.len()] == needle)
}

/// Port of Go `stripTmuxStatusLine`.
fn strip_tmux_status_line(mut buf: Vec<u8>) -> Vec<u8> {
    loop {
        let Some(begin_idx) = find(&buf, b"\x1bP=") else {
            return buf;
        };
        let Some(mid) = find(&buf[begin_idx + 3..], b"\x1bP=") else {
            buf.truncate(begin_idx);
            return buf;
        };
        let Some(end) = find(&buf[begin_idx + 3 + mid + 3..], b"\x1b\\") else {
            buf.truncate(begin_idx);
            return buf;
        };
        let buf_idx = begin_idx + 3 + mid + 3 + end + 2;
        let mut out = Vec::with_capacity(buf.len() - (buf_idx - begin_idx));
        out.extend_from_slice(&buf[..begin_idx]);
        out.extend_from_slice(&buf[buf_idx..]);
        buf = out;
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (0..=haystack.len() - needle.len()).find(|&i| &haystack[i..i + needle.len()] == needle)
}

/// Port of Go `progressCallback` (minimal, no rendering).
pub trait Progress: Send {
    fn on_num(&mut self, _num: i64) {}
    fn on_name(&mut self, _name: &str) {}
    fn on_size(&mut self, _size: i64) {}
    fn on_step(&mut self, _step: i64) {}
    fn on_done(&mut self) {}
    fn set_pre_size(&mut self, _size: i64) {}
    fn set_pause(&mut self, _pausing: bool) {}
    fn set_terminal_columns(&mut self, _columns: i32) {}
    /// Clear the row the bar occupies, so a finished transfer leaves no bar.
    fn erase_line(&mut self) {}
    fn attach_columns_handle(&mut self, _handle: crate::progress::ColumnsHandle) {}
}

impl Transfer {
    // Placeholders implemented by `pipeline.rs`.
    pub(crate) fn send_file_data_legacy(
        &mut self,
        _source: &mut SendSource,
        _size: i64,
    ) -> Result<Vec<u8>, TrzszError> {
        Err(TrzszError::simple("protocol < 2 is not supported"))
    }

    pub(crate) fn recv_file_data_legacy(
        &mut self,
        _target: &mut RecvTarget,
        _size: i64,
    ) -> Result<Vec<u8>, TrzszError> {
        Err(TrzszError::simple("protocol < 2 is not supported"))
    }
}
