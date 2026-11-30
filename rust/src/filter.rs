//! Port of Go `TrzszFilter` (`trzsz/filter.go`): the embeddable wrapper object.
//!
//! Wire it to four streams — client in/out (the terminal) and server in/out
//! (the ssh session / pty) — and call [`TrzszFilter::run`]. The CLI builds the
//! same object over stdin/stdout and a pty, so this is the API library users
//! get (`examples/`).
//!
//! Not covered yet (see RUST_PORT_PLAN.md WP4 / WP5 / WP6): the zmodem pump,
//! tmux control mode and relay-in-filter. The setters exist so callers can arm
//! them once the plumbing lands.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::config::TrzszConfig;
use crate::proto::TransferControl;
use crate::proto::error::TrzszError;
use crate::proto::transfer::Transfer;
use crate::wrapper::{TRIGGER, find_last, parse_trigger, run_client, should_ask_before_stop};

/// Port of Go `filterOptions`.
#[derive(Debug, Clone, Default)]
pub struct FilterOptions {
    /// Go `DetectTraceLog` (`-t`).
    pub detect_trace_log: bool,
    /// Go `EnableZmodem` (`-z`): detection is ported, the pump is not.
    pub enable_zmodem: bool,
    /// Go `EnableDragFile` (`-d`): parsing is ported, the upload hook is not.
    pub enable_drag_file: bool,
    /// Go `EnableOSC52` (`-o`).
    pub enable_osc52: bool,
    pub terminal_columns: u16,
}

/// A writer shared between the input pump and the transfer thread.
pub(crate) type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;

/// Port of Go `TrzszFilter`.
pub struct TrzszFilter {
    client_in: Box<dyn Read + Send>,
    client_out: Box<dyn Write + Send>,
    server_in: SharedWriter,
    server_out: Box<dyn Read + Send>,
    options: FilterOptions,
    config: TrzszConfig,
    active_control: Arc<Mutex<Option<Arc<TransferControl>>>>,
    /// The running lrzsz pump, if `-z` is on and the remote started zmodem.
    zmodem: Arc<Mutex<Option<Arc<crate::zmodem_pump::ZmodemSession>>>>,
    /// Paths queued for the next upload trigger (Go `OneTimeUpload`).
    pending_upload: Arc<Mutex<Option<Vec<String>>>>,
    /// Go `tunnelConnector`: opens the jump host's tunnel port.
    tunnel_connector: Option<crate::relay::TunnelConnector>,
    /// Go `redrawScreenFunc`, called when the terminal width changes.
    redraw_screen: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Live terminal width shared with the progress bar (resize support).
    columns: crate::progress::ColumnsHandle,
    /// Cursor hidden by us, so `reset_terminal` can restore it.
    cursor_hidden: bool,
    closing: Arc<Mutex<bool>>,
}

impl TrzszFilter {
    /// Go `NewTrzszFilter(clientIn, clientOut, serverIn, serverOut, options)`.
    pub fn new(
        client_in: Box<dyn Read + Send>,
        client_out: Box<dyn Write + Send>,
        server_in: Box<dyn Write + Send>,
        server_out: Box<dyn Read + Send>,
        options: FilterOptions,
    ) -> Self {
        if options.detect_trace_log {
            crate::tracelog::global().arm();
        }
        let columns = Arc::new(std::sync::atomic::AtomicI32::new(i32::from(
            options.terminal_columns,
        )));
        Self {
            client_in,
            client_out,
            server_in: Arc::new(Mutex::new(server_in)),
            server_out,
            options,
            config: TrzszConfig::default(),
            active_control: Arc::new(Mutex::new(None)),
            zmodem: Arc::new(Mutex::new(None)),
            pending_upload: Arc::new(Mutex::new(None)),
            tunnel_connector: None,
            redraw_screen: None,
            columns,
            cursor_hidden: false,
            closing: Arc::new(Mutex::new(false)),
        }
    }

    /// A handle on the server writer, for callers that keep their own pty.
    pub fn server_writer(&self) -> SharedWriter {
        Arc::clone(&self.server_in)
    }

    /// Load `~/.trzsz.conf` defaults (the CLI does this before `run`).
    pub fn with_config(mut self, config: TrzszConfig) -> Self {
        self.config = config;
        self
    }

    pub fn options(&self) -> &FilterOptions {
        &self.options
    }

    pub fn config(&self) -> &TrzszConfig {
        &self.config
    }

    /// Go `SetTerminalColumns`.
    pub fn set_terminal_columns(&mut self, columns: u16) {
        self.options.terminal_columns = columns;
        self.columns
            .store(i32::from(columns), std::sync::atomic::Ordering::SeqCst);
        if let Ok(callback) = self.redraw_screen_callback() {
            callback();
        }
    }

    /// The live width handle, so a resize poller can update it.
    pub fn columns_handle(&self) -> crate::progress::ColumnsHandle {
        Arc::clone(&self.columns)
    }

    fn redraw_screen_callback(&self) -> Result<Arc<dyn Fn() + Send + Sync>, ()> {
        self.redraw_screen.clone().ok_or(())
    }

    /// Go `SetRedrawScreenFunc`.
    pub fn set_redraw_screen_func(&mut self, func: Arc<dyn Fn() + Send + Sync>) {
        self.redraw_screen = Some(func);
    }

    /// Go `SetTunnelConnector`: without it a tunneled trigger stays on the
    /// terminal (the server still announces its port).
    pub fn set_tunnel_connector(&mut self, connector: crate::relay::TunnelConnector) {
        self.tunnel_connector = Some(connector);
    }

    /// Go `SetZmodemAutoRename`.
    pub fn set_zmodem_auto_rename(&mut self, auto_rename: bool) {
        self.config.zmodem_auto_rename = Some(auto_rename);
    }

    /// Go `ResetTerminal`: show the cursor again if we hid it.
    pub fn reset_terminal(&mut self) {
        if self.cursor_hidden {
            let mut out = std::io::stdout();
            let _ = out.write_all(b"\x1b[?25h");
            let _ = out.flush();
            self.cursor_hidden = false;
        }
    }

    /// Hides the cursor while a transfer runs (Go `hideCursor`).
    pub fn hide_cursor(&mut self) {
        if !self.cursor_hidden {
            let mut out = std::io::stdout();
            let _ = out.write_all(b"\x1b[?25l");
            let _ = out.flush();
            self.cursor_hidden = true;
        }
    }

    /// Go `SetDefaultUploadPath`.
    pub fn set_default_upload_path(&mut self, path: impl Into<String>) {
        self.config.default_upload_path = Some(path.into());
    }

    /// Go `SetDefaultDownloadPath`.
    pub fn set_default_download_path(&mut self, path: impl Into<String>) {
        self.config.default_download_path = Some(path.into());
    }

    /// Go `SetAllowedAutoUploadDirs`.
    pub fn set_allowed_auto_upload_dirs(&mut self, dirs: impl Into<String>) {
        self.config.allowed_auto_upload_dirs = Some(dirs.into());
    }

    /// Go `SetDragFileUploadCommand`.
    pub fn set_drag_file_upload_command(&mut self, command: impl Into<String>) {
        self.config.drag_file_upload_command = Some(command.into());
    }

    /// Go `SetProgressColorPair`.
    pub fn set_progress_color_pair(&mut self, pair: impl Into<String>) {
        self.config.progress_color_pair = Some(pair.into());
    }

    /// Go `IsTransferringFiles`.
    pub fn is_transferring_files(&self) -> bool {
        self.active_control
            .lock()
            .map(|slot| slot.is_some())
            .unwrap_or(false)
    }

    /// Go `StopTransferringFiles`.
    pub fn stop_transferring_files(&self, stop_and_delete: bool) {
        if let Ok(slot) = self.active_control.lock()
            && let Some(control) = slot.as_ref()
        {
            control.stop(stop_and_delete, std::time::Duration::ZERO);
        }
    }

    /// Go `UploadFiles`: queue paths for the next upload trigger.
    pub fn upload_files(&self, paths: Vec<String>) {
        if let Ok(mut slot) = self.pending_upload.lock() {
            *slot = Some(paths);
        }
    }

    /// Go `OneTimeUpload`: upload once, then fall back to the configured paths.
    pub fn one_time_upload(&self, paths: Vec<String>) {
        self.upload_files(paths);
    }

    /// Go `Close`: stop the loop.
    pub fn close(&self) {
        if let Ok(mut closing) = self.closing.lock() {
            *closing = true;
        }
    }

    fn is_closing(&self) -> bool {
        self.closing.lock().map(|closing| *closing).unwrap_or(true)
    }

    /// Go `Run`: pump the server output into the client, inject trzsz when the
    /// server prints a trigger, and hand client input to the running transfer.
    pub fn run(&mut self) -> Result<(), TrzszError> {
        self.spawn_input_pump();

        let mut buf = vec![0u8; 16 * 1024];
        let mut tail: Vec<u8> = Vec::new();
        let mut osc52 = self
            .options
            .enable_osc52
            .then(crate::osc52::Osc52Detector::new);
        let mut worker: Option<std::thread::JoinHandle<Result<String, TrzszError>>> = None;
        // Shared with the transfer thread and the zmodem pump, so a client
        // writer clone is possible (Go passes `clientOut` around).
        let client_out: SharedWriter = Arc::new(Mutex::new(std::mem::replace(
            &mut self.client_out,
            Box::new(std::io::sink()),
        )));

        loop {
            if self.is_closing() {
                break;
            }
            let n = match self.server_out.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let chunk = &buf[..n];
            if let Some(detector) = osc52.as_mut() {
                detector.detect(chunk);
            }

            let control = self.active_control.lock().expect("control lock").clone();
            if let Some(control) = control {
                if control.buffer_sender().send(chunk.to_vec()).is_err() {
                    break;
                }
                // Finish the hand-off once the client thread is done.
                if worker.as_ref().is_some_and(|handle| handle.is_finished())
                    && let Some(handle) = worker.take()
                {
                    let result = handle.join().unwrap_or_else(|_| {
                        Err(TrzszError::simple("client transfer thread panicked"))
                    });
                    *self.active_control.lock().expect("control lock") = None;
                    if let Err(e) = result {
                        write_client(&client_out, format!("\r\ntrzsz: {e}\r\n").as_bytes());
                    }
                }
                continue;
            }

            // A running zmodem client swallows the server output.
            if let Some(session) = self.zmodem.lock().expect("zmodem lock").clone() {
                if session.is_transferring_files() {
                    session.handle_server_output(chunk);
                    continue;
                }
                *self.zmodem.lock().expect("zmodem lock") = None;
            }

            let mut search = tail.clone();
            search.extend_from_slice(chunk);
            if let Some(trigger) = parse_trigger(&search) {
                let trigger_at = find_last(&search, TRIGGER).unwrap_or(search.len());
                write_client(&client_out, &search[..trigger_at]);
                tail.clear();

                let config = self.config_for_trigger();
                let mut transfer =
                    Transfer::new(Box::new(SharedPtyWriter(Arc::clone(&self.server_in))));
                transfer.prompt_ask_stop = should_ask_before_stop(&trigger.version);
                // Let the progress bar follow a resize.
                transfer.set_progress_columns_handle(Arc::clone(&self.columns));
                // Go `tmuxccWriteAll` framing when the trigger came wrapped.
                if !trigger.tmux_pane_id.is_empty() {
                    transfer.set_tmux_pane_id(trigger.tmux_pane_id.clone());
                }
                let control = transfer.control();
                control.set_prompt_output(Box::new(std::io::stdout()));
                // Go `handleTrzsz`: connect the tunnel before any protocol line
                // is written, so `ACT` already travels over it.
                if trigger.port > 0
                    && !trigger.unique_id.is_empty()
                    && let Some(connector) = self.tunnel_connector.clone()
                {
                    transfer.connect_to_tunnel(
                        move |port| connector(port),
                        &trigger.unique_id,
                        trigger.port,
                    );
                }
                *self.active_control.lock().expect("control lock") = Some(control);
                worker = Some(std::thread::spawn(move || {
                    run_client(&mut transfer, &trigger, &config)
                }));
                continue;
            }

            // Go detects the lrzsz handshake right before forwarding the bytes.
            if self.options.enable_zmodem
                && let Some(detected) = crate::zmodem::detect_zmodem(
                    &search,
                    self.config.zmodem_auto_rename.unwrap_or(false),
                )
            {
                write_client(&client_out, chunk);
                self.start_zmodem(detected, &client_out);
                tail.clear();
                continue;
            }

            let out = crate::tracelog::write_log(chunk, "svrout");
            write_client(&client_out, &out);

            tail.extend_from_slice(chunk);
            if tail.len() > 256 {
                let drain = tail.len() - 256;
                tail.drain(..drain);
            }
        }

        if let Some(handle) = worker.take() {
            let _ = handle.join();
        }
        self.client_out = Box::new(SharedPtyWriter(client_out));
        Ok(())
    }

    /// Port of Go `handleZmodemEvent` + `uploadFiles` / `downloadFiles`: launch
    /// the local lrzsz client and start the pump.
    fn start_zmodem(&self, detected: crate::zmodem::ZmodemTransfer, client_out: &SharedWriter) {
        use crate::zmodem::ZmodemDirection;

        let upload = detected.direction == ZmodemDirection::Upload;
        let files = if upload {
            self.config_for_trigger()
                .default_upload_path
                .map(|path| {
                    path.split(';')
                        .filter(|item| !item.is_empty())
                        .map(crate::proto::source_file::resolve_home_dir)
                        .collect::<Vec<String>>()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let download_path = self
            .config
            .default_download_path
            .as_ref()
            .map(|path| std::path::PathBuf::from(crate::proto::source_file::resolve_home_dir(path)))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        let server_in = Arc::clone(&self.server_in);
        let client_out = Arc::clone(client_out);
        let slot = Arc::clone(&self.zmodem);
        let direction = if upload {
            crate::zmodem_pump::Direction::Upload
        } else {
            crate::zmodem_pump::Direction::Download
        };

        std::thread::spawn(move || {
            // Go waits 100 ms: the server may fail before the client starts.
            std::thread::sleep(std::time::Duration::from_millis(100));
            let process = match crate::zmodem::launch(&detected, &files, &download_path) {
                Ok(process) => process,
                Err(e) => {
                    write_client(&client_out, format!("\r\n{e}\r\n").as_bytes());
                    return;
                }
            };
            let session = Arc::new(crate::zmodem_pump::ZmodemSession::new(
                Box::new(process.stdin),
                Box::new(SharedPtyWriter(Arc::clone(&server_in))),
                Box::new(SharedPtyWriter(Arc::clone(&client_out))),
                direction,
            ));
            *slot.lock().expect("zmodem lock") = Some(Arc::clone(&session));

            let stderr_session = Arc::clone(&session);
            let stderr = process.stderr;
            std::thread::spawn(move || {
                use std::io::BufRead;
                for line in std::io::BufReader::new(stderr).lines() {
                    match line {
                        Ok(line) => stderr_session.handle_stderr_line(&line),
                        Err(_) => break,
                    }
                }
            });

            let mut child = process.child;
            std::thread::spawn(move || crate::zmodem_pump::ensure_client_exit(&mut child));

            session.pump_client_output(process.stdout);
            *slot.lock().expect("zmodem lock") = None;
        });
    }

    /// The queued `one_time_upload` wins over the configured upload path.
    fn config_for_trigger(&self) -> TrzszConfig {
        let mut config = self.config.clone();
        if let Ok(mut pending) = self.pending_upload.lock()
            && let Some(paths) = pending.take()
        {
            config.default_upload_path = Some(paths.join(";"));
        }
        config
    }

    /// Port of the client input half of Go `filter.go`: while a transfer runs,
    /// keystrokes belong to it (Ctrl-C prompt); otherwise they go to the server
    /// unless they are a dragged path (`-d`), which starts an upload instead.
    fn spawn_input_pump(&mut self) {
        let mut client_in = std::mem::replace(&mut self.client_in, Box::new(std::io::empty()));
        let server_in = Arc::clone(&self.server_in);
        let active_control = Arc::clone(&self.active_control);
        let closing = Arc::clone(&self.closing);
        let zmodem = Arc::clone(&self.zmodem);
        let drag = self.options.enable_drag_file.then(|| DragState {
            upload_command: self
                .config
                .drag_file_upload_command
                .clone()
                .unwrap_or_else(|| "trz".to_string()),
            buffer: Vec::new(),
        });
        let mut drag = drag.map(|state| Arc::new(Mutex::new(state)));
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                if closing.lock().map(|closing| *closing).unwrap_or(true) {
                    return;
                }
                match client_in.read(&mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        if let Some(control) = active_control.lock().expect("control lock").clone()
                        {
                            control.handle_client_input(chunk);
                            continue;
                        }
                        // Go `sendInput`: Ctrl-C interrupts a running lrzsz client.
                        if let Some(session) = zmodem.lock().expect("zmodem lock").clone() {
                            if chunk == b"\x03" {
                                session.stop_transferring_files();
                            }
                            if session.is_transferring_files() {
                                continue;
                            }
                        }
                        if let Some(state) = drag.as_mut()
                            && handle_drag_input(state, &server_in, chunk)
                        {
                            continue;
                        }
                        let chunk = crate::tracelog::write_log(chunk, "stdin");
                        let mut writer = server_in.lock().expect("server writer lock");
                        if writer.write_all(&chunk).is_err() {
                            return;
                        }
                        let _ = writer.flush();
                    }
                }
            }
        });
    }
}

/// Writer that hands transfer output to the server (and traces it).
struct SharedPtyWriter(SharedWriter);

/// Write to the client stream held behind the shared lock.
fn write_client(client_out: &SharedWriter, buf: &[u8]) {
    if let Ok(mut out) = client_out.lock() {
        let _ = out.write_all(buf);
        let _ = out.flush();
    }
}

/// State of the drag detection while the operator is still dropping files.
struct DragState {
    upload_command: String,
    buffer: Vec<u8>,
}

/// Go `uploadDragFiles` command line: `trz`, plus `-d` for directories.
pub(crate) fn drag_upload_command(base: &str, has_dir: bool) -> String {
    if has_dir {
        format!("{base} -d")
    } else {
        base.to_string()
    }
}

/// Handles one client input chunk with drag detection enabled.
///
/// Returns `true` when the chunk was taken over (either buffered as a possible
/// drop, or turned into an upload), mirroring Go's `sendInput` where dropped
/// paths are never forwarded to the server.
fn handle_drag_input(
    state: &Arc<Mutex<DragState>>,
    server_in: &SharedWriter,
    chunk: &[u8],
) -> bool {
    let (buffered, candidate) = {
        let Ok(mut state) = state.lock() else {
            return false;
        };
        if !state.buffer.is_empty() {
            state.buffer.extend_from_slice(chunk);
            (true, false)
        } else {
            let info = crate::drag::detect_drag_files(chunk);
            if info.files.is_empty() && !info.prefix {
                (false, false)
            } else {
                state.buffer.extend_from_slice(chunk);
                (true, true)
            }
        }
    };
    if !buffered {
        return false;
    }
    if candidate {
        // Go waits 300 ms for the rest of the paste / drop, then decides.
        let state = Arc::clone(state);
        let server_in = Arc::clone(server_in);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            let (buffer, command) = {
                let Ok(mut state) = state.lock() else {
                    return;
                };
                let buffer = std::mem::take(&mut state.buffer);
                (buffer, state.upload_command.clone())
            };
            let info = crate::drag::detect_drag_files(&buffer);
            if info.files.is_empty() {
                // Not a drop after all: forward it untouched.
                if let Ok(mut writer) = server_in.lock() {
                    let _ = writer.write_all(&buffer);
                    let _ = writer.flush();
                }
                return;
            }
            let upload = format!("{}\r", drag_upload_command(&command, info.has_dir));
            let upload = crate::tracelog::write_log(upload.as_bytes(), "upload");
            if let Ok(mut writer) = server_in.lock() {
                // Ctrl-C first, so a running trz / tsz is cancelled.
                let _ = writer.write_all(&[0x03]);
                let _ = writer.flush();
                std::thread::sleep(std::time::Duration::from_millis(200));
                let _ = writer.write_all(&upload);
                let _ = writer.flush();
            }
        });
    }
    true
}

impl Write for SharedPtyWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut writer = self.0.lock().expect("server writer lock");
        writer.write_all(buf)?;
        writer.flush()?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut writer = self.0.lock().expect("server writer lock");
        writer.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    fn filter() -> TrzszFilter {
        TrzszFilter::new(
            Box::new(std::io::empty()),
            Box::new(std::io::sink()),
            Box::new(std::io::sink()),
            Box::new(std::io::empty()),
            FilterOptions::default(),
        )
    }

    #[test]
    fn setters_land_in_the_options_and_config() {
        let mut filter = filter();
        filter.set_terminal_columns(120);
        filter.set_default_download_path("/tmp/dl");
        filter.set_default_upload_path("/tmp/ul");
        filter.set_progress_color_pair("1;2;3");
        filter.set_allowed_auto_upload_dirs("/tmp/a;/tmp/b");
        filter.set_drag_file_upload_command("echo");
        assert_eq!(filter.options().terminal_columns, 120);
        assert_eq!(
            filter.config().default_download_path.as_deref(),
            Some("/tmp/dl")
        );
        assert_eq!(
            filter.config().default_upload_path.as_deref(),
            Some("/tmp/ul")
        );
        assert_eq!(
            filter.config().progress_color_pair.as_deref(),
            Some("1;2;3")
        );
        assert_eq!(
            filter.config().allowed_auto_upload_dirs.as_deref(),
            Some("/tmp/a;/tmp/b")
        );
        assert!(!filter.is_transferring_files());
    }

    #[test]
    fn close_stops_the_run_loop() {
        let mut filter = filter();
        filter.close();
        assert!(filter.run().is_ok());
    }

    /// Go `handleTrzsz`: a trigger announcing a tunnel port makes the client
    /// dial it through the connector before any protocol line is written.
    #[test]
    fn tunneled_trigger_dials_the_connector() {
        use std::sync::atomic::{AtomicBool, Ordering};

        static DIALED: AtomicBool = AtomicBool::new(false);
        DIALED.store(false, Ordering::SeqCst);

        // A stand-in for the server's tunnel port: hello exchange only.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (act_tx, act_rx) = crossbeam_channel::bounded::<String>(1);
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 100];
            let n = match stream.read(&mut buf) {
                Ok(n) => n,
                Err(_) => return,
            };
            let hello = String::from_utf8_lossy(&buf[..n]).into_owned();
            let uid = hello
                .trim_start_matches("::TRZSZ::CLIENT::HELLO::")
                .split(':')
                .next()
                .unwrap_or_default()
                .to_string();
            let _ = stream.write_all(format!("::TRZSZ::SERVER::HELLO::{uid}:{port}").as_bytes());
            // Whatever the client writes next (the ACT line) proves the
            // transfer moved onto the tunnel.
            let n = stream.read(&mut buf).unwrap_or(0);
            let _ = act_tx.send(String::from_utf8_lossy(&buf[..n]).into_owned());
            // Fail the handshake so the client gives up quickly.
            let _ = stream.write_all(b"#fail:boom\r\n");
        });

        let client: Arc<StdMutex<Vec<u8>>> = Arc::new(StdMutex::new(Vec::new()));
        let server_in: Arc<StdMutex<Vec<u8>>> = Arc::new(StdMutex::new(Vec::new()));
        let trigger = format!("::TRZSZ:TRANSFER:S:1.2.0:1680000000000:{port}\r\n");
        let mut filter = TrzszFilter::new(
            Box::new(std::io::Cursor::new(Vec::<u8>::new())),
            Box::new(RecordingWriter(client)),
            Box::new(RecordingWriter(server_in)),
            Box::new(std::io::Cursor::new(trigger.into_bytes())),
            FilterOptions::default(),
        );
        filter.set_tunnel_connector(Arc::new(move |port: u16| {
            DIALED.store(true, Ordering::SeqCst);
            std::net::TcpStream::connect(("127.0.0.1", port)).ok()
        }));
        // The run loop waits for the peer, so drive it in the background and
        // assert on the two observable effects instead of on its return.
        std::thread::spawn(move || {
            let _ = filter.run();
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !DIALED.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(DIALED.load(Ordering::SeqCst), "connector was not used");
        let first_line = act_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap_or_default();
        assert!(
            first_line.starts_with("#ACT:"),
            "expected the ACT over the tunnel, got {first_line:?}"
        );
    }

    #[test]
    fn missing_setters_are_wired() {
        let mut filter = filter();
        filter.set_zmodem_auto_rename(true);
        assert_eq!(filter.config().zmodem_auto_rename, Some(true));

        let redrawn = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&redrawn);
        filter.set_redraw_screen_func(Arc::new(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        filter.set_terminal_columns(100);
        assert_eq!(filter.options().terminal_columns, 100);
        assert_eq!(redrawn.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Cursor state toggles exactly once each way.
        filter.hide_cursor();
        assert!(filter.cursor_hidden);
        filter.reset_terminal();
        assert!(!filter.cursor_hidden);
    }

    #[test]
    fn queued_upload_replaces_the_configured_path() {
        let filter = filter();
        filter.upload_files(vec!["/tmp/a".to_string(), "/tmp/b".to_string()]);
        assert_eq!(
            filter.config_for_trigger().default_upload_path.as_deref(),
            Some("/tmp/a;/tmp/b")
        );
        // Consumed once.
        assert!(filter.config_for_trigger().default_upload_path.is_none());
    }

    #[test]
    fn drag_upload_command_adds_directory_flag() {
        assert_eq!(drag_upload_command("trz", false), "trz");
        assert_eq!(drag_upload_command("trz", true), "trz -d");
        assert_eq!(drag_upload_command("my-trz -y", true), "my-trz -y -d");
    }

    /// A dropped path becomes `Ctrl-C` + `trz` in front of the server and is
    /// never forwarded as terminal input.
    #[test]
    fn dropped_path_triggers_an_upload() {
        let dir = std::env::temp_dir().join(format!(
            "trzsz-rs-drag-upload-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("dropped.txt");
        std::fs::write(&file, b"x").unwrap();

        let written: Arc<StdMutex<Vec<u8>>> = Arc::new(StdMutex::new(Vec::new()));
        let sink = Arc::clone(&written);
        let server_in: SharedWriter = Arc::new(Mutex::new(
            Box::new(RecordingWriter(sink)) as Box<dyn Write + Send>
        ));
        let state = Arc::new(Mutex::new(DragState {
            upload_command: "trz".to_string(),
            buffer: Vec::new(),
        }));

        let input = format!("{}\r", file.to_string_lossy());
        assert!(handle_drag_input(&state, &server_in, input.as_bytes()));
        std::thread::sleep(std::time::Duration::from_millis(700));

        let written = written.lock().unwrap().clone();
        assert_eq!(written.first(), Some(&0x03), "Ctrl-C first: {written:?}");
        let text = String::from_utf8_lossy(&written);
        assert!(text.contains("trz\r"), "upload command missing: {text:?}");
        assert!(!text.contains("dropped.txt"), "path leaked to the server");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn control_mode_trigger_carries_the_pane() {
        let output = b"%output %7 ::TRZSZ:TRANSFER:S:1.2.0:1680000000000:0\r\n";
        let (prefix, pane) = crate::wrapper::tmux_control_prefix(output).expect("tmux prefix");
        assert_eq!(prefix, "%output %7 ");
        assert_eq!(pane, "%7");
        let trigger = crate::wrapper::parse_trigger(output).expect("trigger");
        assert_eq!(trigger.tmux_pane_id, "%7");
        assert_eq!(trigger.mode, 'S');
        // A plain trigger has no tmux wrapper.
        let plain =
            crate::wrapper::parse_trigger(b"\x1b[s::TRZSZ:TRANSFER:R:1.2.0:1680000000000:0\r\n");
        assert_eq!(plain.unwrap().tmux_pane_id, "");
    }

    #[test]
    fn plain_typing_is_forwarded() {
        let written: Arc<StdMutex<Vec<u8>>> = Arc::new(StdMutex::new(Vec::new()));
        let sink = Arc::clone(&written);
        let server_in: SharedWriter = Arc::new(Mutex::new(
            Box::new(RecordingWriter(sink)) as Box<dyn Write + Send>
        ));
        let state = Arc::new(Mutex::new(DragState {
            upload_command: "trz".to_string(),
            buffer: Vec::new(),
        }));
        assert!(!handle_drag_input(&state, &server_in, b"ls\r"));
        assert!(written.lock().unwrap().is_empty());
    }

    struct RecordingWriter(Arc<StdMutex<Vec<u8>>>);

    impl Write for RecordingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
}
