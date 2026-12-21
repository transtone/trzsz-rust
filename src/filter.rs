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
    /// Go `TrzszOptions.Timeout` / `trz --timeout`: how long a single step may
    /// wait for the peer before giving up. Zero keeps the old behaviour of
    /// waiting forever, which is what a lost tunnel would otherwise do.
    pub timeout: std::time::Duration,
}

/// Debug tracing, enabled with `TRZSZ_DEBUG=1` (stderr only).
/// Debug tracing goes to a file, never to the terminal: this process's stdout
/// *is* the remote terminal, and inside zellij or tmux a line written there
/// lands in the middle of another program's render. `TRZSZ_DEBUG=1` turns it
/// on; the log is `%TEMP%\trzsz-debug.log` (`/tmp` elsewhere).
pub(crate) fn debug_log(message: &str) {
    if std::env::var_os("TRZSZ_DEBUG").is_none() {
        return;
    }
    use std::io::Write;
    let path = std::env::temp_dir().join("trzsz-debug.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{message}");
    }
}

/// How many trailing bytes of `buf` could still turn out to be the start of a
/// trigger marker, and so must not be shown to the client yet.
///
/// Server output is forwarded in the same read it arrives (Go does the same), but
/// a marker that straddles two reads would leak its prefix onto the screen: inside
/// zellij that showed up as a stray `::TRZSZ:TRAN` line. Holding back at most
/// `TRIGGER.len() - 1` bytes — and only when they really are a prefix of the
/// marker — costs nothing on ordinary output.
fn trigger_tail_len(buf: &[u8]) -> usize {
    // Two bytes at least: a lone `:` is common in ordinary output (prompts end
    // with it) and holding it back would hide it until the next write.
    let max = TRIGGER.len().saturating_sub(1).min(buf.len());
    for len in (2..=max).rev() {
        if buf[buf.len() - len..] == TRIGGER[..len] {
            return len;
        }
    }
    0
}

/// Port of Go `isVT100End`.
fn is_vt100_end(b: u8) -> bool {
    b.is_ascii_alphabetic()
}

/// Port of Go `trimVT100`: drop `ESC [ ... <letter>` sequences.
pub fn trim_vt100(buf: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(buf.len());
    let mut skip = false;
    for &b in buf {
        if skip {
            if is_vt100_end(b) {
                skip = false;
            }
        } else if b == 0x1b {
            skip = true;
        } else {
            out.push(b);
        }
    }
    out
}

/// Port of Go `isPathWithinDir`: is `abs_path` inside `abs_dir`?
pub fn is_path_within_dir(abs_path: &std::path::Path, abs_dir: &std::path::Path) -> bool {
    match abs_path.strip_prefix(abs_dir) {
        Ok(rest) => rest.components().next().is_none_or(|_| true),
        Err(_) => abs_path == abs_dir,
    }
}

/// A writer shared between the input pump and the transfer thread.
pub(crate) type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;

/// Result channel of a one time upload (Go `oneTimeUploadResult`).
pub type OneTimeResult = crossbeam_channel::Sender<Result<(), TrzszError>>;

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
    /// The upload command we just sent; its echo is swallowed (Go
    /// `skipUploadCommand` + `currentUploadCommand`).
    skip_upload_command: Arc<Mutex<Option<String>>>,
    /// Result of a one time upload, reported once the transfer ends.
    one_time_result: Arc<Mutex<Option<OneTimeResult>>>,
    /// Go `tunnelConnector`: opens the jump host's tunnel port.
    tunnel_connector: Option<crate::relay::TunnelConnector>,
    /// Go `redrawScreenFunc`, called when the terminal width changes.
    redraw_screen: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Live terminal width shared with the progress bar (resize support).
    columns: crate::progress::ColumnsHandle,
    /// Cursor hidden by us, so `reset_terminal` can restore it.
    cursor_hidden: bool,
    /// The run (`mode:unique_id:port`) already handled, so a re-rendering
    /// multiplexer replaying the trigger cannot start it twice.
    consumed_trigger: Arc<Mutex<Option<String>>>,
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
            skip_upload_command: Arc::new(Mutex::new(None)),
            one_time_result: Arc::new(Mutex::new(None)),
            tunnel_connector: None,
            redraw_screen: None,
            columns,
            cursor_hidden: false,
            consumed_trigger: Arc::new(Mutex::new(None)),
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
    pub fn upload_files(&self, paths: Vec<String>) -> Result<(), TrzszError> {
        if paths.is_empty() {
            return Err(TrzszError::simple("nothing to upload"));
        }
        for (idx, path) in paths.iter().enumerate() {
            let meta =
                std::fs::metadata(path).map_err(|e| TrzszError::simple(format!("{path}: {e}")))?;
            let directory = meta.is_dir();
            if idx == 0 {
                crate::proto::source_file::check_paths_readable(
                    std::slice::from_ref(path),
                    directory,
                )?;
            } else if !meta.is_file() && !directory {
                return Err(TrzszError::simple(format!(
                    "{path}: not a file or directory"
                )));
            }
        }
        if let Ok(mut slot) = self.pending_upload.lock() {
            *slot = Some(paths);
        }
        Ok(())
    }

    /// Go `OneTimeUpload`: upload once, and report when it did not start.
    ///
    /// Go waits 10 s and then fails the call if the server never asked for the
    /// files; the returned channel gets that error at most once.
    pub fn one_time_upload(
        &self,
        paths: Vec<String>,
    ) -> Result<crossbeam_channel::Receiver<Result<(), TrzszError>>, TrzszError> {
        self.upload_files(paths)?;
        let (tx, rx) = crossbeam_channel::bounded(1);
        if let Ok(mut slot) = self.one_time_result.lock() {
            *slot = Some(tx.clone());
        }
        let armed = Arc::clone(&self.one_time_result);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(10));
            // Only complain when the queued upload was never picked up; a real
            // run takes the sender out of the slot and reports its own result.
            let Ok(mut slot) = armed.lock() else { return };
            if let Some(tx) = slot.take() {
                let _ = tx.try_send(Err(TrzszError::simple(
                    "the upload did not start, possibly because trzsz is not installed or trz is not found on the server",
                )));
            }
        });
        Ok(rx)
    }

    /// Port of Go `checkAutoUploadAllowed`: the `.trzsz.conf` allowlist decides
    /// which paths a drop may upload.
    pub fn check_auto_upload_allowed(&self, files: &[String]) -> Result<(), TrzszError> {
        let Some(dirs) = self.config.allowed_auto_upload_dirs.as_deref() else {
            return Err(TrzszError::simple(
                "Auto upload is disabled: no allowed upload directories configured",
            ));
        };
        let allowed: Vec<std::path::PathBuf> = dirs
            .split(';')
            .filter(|item| !item.trim().is_empty())
            .map(|item| {
                let resolved = crate::proto::source_file::resolve_home_dir(item.trim());
                std::path::absolute(&resolved).unwrap_or_else(|_| resolved.into())
            })
            .collect();
        if allowed.is_empty() {
            return Err(TrzszError::simple(
                "Auto upload is disabled: no allowed upload directories configured",
            ));
        }
        for file in files {
            let path = std::path::Path::new(file);
            if !path.is_absolute() {
                return Err(TrzszError::simple(format!(
                    "File path must be absolute: {file}"
                )));
            }
            let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
            if !allowed.iter().any(|dir| is_path_within_dir(&abs, dir)) {
                return Err(TrzszError::simple(format!(
                    "File is outside the allowed auto upload directories: {file}"
                )));
            }
        }
        Ok(())
    }

    /// The active transfer control, for signal handlers that must stop it.
    pub fn control_handle(&self) -> Arc<Mutex<Option<Arc<TransferControl>>>> {
        Arc::clone(&self.active_control)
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
        // Bytes read but not yet forwarded: only a possible trigger prefix, so
        // that a marker split across two reads never reaches the screen.
        let mut pending: Vec<u8> = Vec::new();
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
            debug_log(&format!(
                "pty-read {n}: {:?}",
                String::from_utf8_lossy(&chunk[..chunk.len().min(90)])
            ));
            if let Some(detector) = osc52.as_mut() {
                detector.detect(chunk);
            }

            let control = self.active_control.lock().expect("control lock").clone();
            if let Some(control) = control {
                // Hand the chunk to a live transfer, but only once the transfer has
                // the stream: while the client is still asking the user for a file
                // (the picker runs before `send_action`, Go order) the terminal is
                // still the user's and output must keep flowing, or the session
                // looks frozen.
                let live = control.is_accepting()
                    && !worker.as_ref().is_some_and(|handle| handle.is_finished())
                    && control.buffer_sender().send(chunk.to_vec()).is_ok();
                if live {
                    continue;
                }
                if worker.as_ref().is_some_and(|handle| handle.is_finished()) {
                    if let Some(handle) = worker.take() {
                        let result = handle.join().unwrap_or_else(|_| {
                            Err(TrzszError::simple("client transfer thread panicked"))
                        });
                        debug_log(&format!("worker done: {result:?}"));
                    }
                    // Only now is the stream the terminal's again: clearing it
                    // while the worker is still picking files would orphan a
                    // transfer that has not even started.
                    *self.active_control.lock().expect("control lock") = None;
                }
                // Fall through: this chunk is ordinary terminal output.
            }

            // A running zmodem client swallows the server output.
            if let Some(session) = self.zmodem.lock().expect("zmodem lock").clone() {
                if session.is_transferring_files() {
                    session.handle_server_output(chunk);
                    continue;
                }
                *self.zmodem.lock().expect("zmodem lock") = None;
            }

            // Go `skipUploadCommand`: the echoed upload command is replaced by
            // one blank line instead of reaching the terminal.
            let pending_skip = self
                .skip_upload_command
                .lock()
                .ok()
                .and_then(|slot| slot.clone());
            if let Some(command) = pending_skip {
                let echo = String::from_utf8_lossy(&trim_vt100(chunk))
                    .trim_end_matches(['\r', '\n'])
                    .to_string();
                if echo.trim() == command {
                    if let Ok(mut slot) = self.skip_upload_command.lock() {
                        *slot = None;
                    }
                    write_client(&client_out, b"\r\n");
                    continue;
                }
            }

            let mut search = std::mem::take(&mut pending);
            search.extend_from_slice(chunk);
            // A multiplexer (zellij, tmux with `allow-passthrough` off) re-renders
            // the pane and can slip escape sequences into the trigger line, so
            // look for it in the VT100-stripped copy as well.
            let trigger = parse_trigger(&search).or_else(|| parse_trigger(&trim_vt100(&search)));
            if let Some(trigger) = trigger {
                // zellij (and tmux without passthrough) replays the pane on every
                // repaint, so the same trigger line comes back again and again.
                // Handling it again dials the tunnel again and writes another
                // `ACT` line into the pane, which makes the multiplexer repaint
                // again — a feedback loop that floods the screen until the
                // transfer times out. One run is handled once; a genuine second
                // `trz` has a new timestamp in its `unique_id`.
                let run = format!("{}:{}:{}", trigger.mode, trigger.unique_id, trigger.port);
                let seen_before = self
                    .consumed_trigger
                    .lock()
                    .map(|slot| slot.as_deref() == Some(run.as_str()))
                    .unwrap_or(false);
                if seen_before {
                    // A repaint of a trigger that was already handled: swallow the
                    // whole chunk. Echoing it would redraw the leftover line on
                    // every repaint — that is the visible flood — and the pane
                    // settles on its own once nothing writes back to it.
                    debug_log("a replayed trigger was ignored");
                    continue;
                }
                // Go `detectTrzsz`: cut the read buffer in place at the marker and
                // send what precedes it. Nothing of the buffer was sent earlier —
                // only a held-back trigger prefix can be in `search` — so this
                // forwards every byte exactly once, with no history replayed.
                if let Some(at) = find_last(&search, TRIGGER) {
                    write_client(&client_out, &search[..at]);
                } else {
                    let cleaned = trim_vt100(&search);
                    if let Some(at) = find_last(&cleaned, TRIGGER) {
                        write_client(&client_out, &cleaned[..at]);
                    }
                }
                if let Ok(mut slot) = self.consumed_trigger.lock() {
                    *slot = Some(run);
                }
                debug_log("trigger detected");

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
                // Go `TrzszOptions.Timeout`: the client's own deadline, so a
                // peer that stops talking (a tunnel that dies mid-transfer)
                // fails instead of blocking forever. The server's `CFG` still
                // overrides it once it arrives.
                if !self.options.timeout.is_zero() {
                    transfer.set_timeout(self.options.timeout);
                }
                // Go `handleTrzsz`: connect the tunnel before any protocol line
                // is written, so `ACT` already travels over it. Go dials it and
                // carries on either way: when the tunnel is unavailable the
                // protocol runs over the terminal stream, exactly as it does
                // without a tunnel-capable peer. Cancelling here instead made
                // every transfer fail on hosts where the peer's listener is not
                // reachable, with three lines of warnings written into the pane.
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
                let one_time = Arc::clone(&self.one_time_result);
                let active_control = Arc::clone(&self.active_control);
                let worker_out = Arc::clone(&client_out);
                worker = Some(std::thread::spawn(move || {
                    let result = run_client(&mut transfer, &trigger, &config);
                    // Report the failure from here: the loop only wakes on the next
                    // server chunk, and after a local error the peer is usually
                    // waiting for us, so the message would never be shown.
                    if let Err(e) = &result {
                        write_client(&worker_out, format!("\r\ntrzsz: {e}\r\n").as_bytes());
                    }
                    // Nothing reads this transfer's buffer any more. Until the
                    // filter loop notices (it only checks when the next chunk
                    // arrives), server output — the final `Saved …` message that
                    // clears the progress bar — is fed into a buffer nobody
                    // drains, and is lost.
                    if let Ok(mut slot) = active_control.lock() {
                        *slot = None;
                    }
                    // Go `setOneTimeUploadResult`: the queued upload reports here,
                    // so the 10 s "did not start" timer must not also fire.
                    if let Ok(mut slot) = one_time.lock()
                        && let Some(tx) = slot.take()
                    {
                        let report = match &result {
                            Ok(_) => Ok(()),
                            Err(e) => Err(TrzszError::simple(e.to_string())),
                        };
                        let _ = tx.try_send(report);
                    }
                    result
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
                write_client(&client_out, &search);
                self.start_zmodem(detected, &client_out);
                continue;
            }

            let hold = trigger_tail_len(&search);
            let keep = search.len() - hold;
            if keep > 0 {
                let out = crate::tracelog::write_log(&search[..keep], "svrout");
                write_client(&client_out, &out);
            }
            pending.extend_from_slice(&search[keep..]);
        }

        // End of the server stream: whatever was held back is ordinary output.
        if !pending.is_empty() {
            write_client(&client_out, &pending);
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
            // Go `hideCursor` while lrzsz owns the terminal.
            write_client(&client_out, b"\x1b[?25l");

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
            // Go shows the cursor again when the pump ends.
            write_client(&client_out, b"\x1b[?25h");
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
        let drag = drag.map(|state| Arc::new(Mutex::new(state)));
        let skip_command = Arc::clone(&self.skip_upload_command);
        let allowed_dirs = auto_upload_dirs(&self.config);
        // Go `wrapInput`: the old Warp terminal must not see drag detection from
        // the very first byte, or its block feature breaks.
        let warp_delay = drag.is_some() && is_warp_terminal();
        std::thread::spawn(move || {
            if warp_delay {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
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
                            && control.is_accepting()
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
                        if let Some(state) = drag.as_ref()
                            && handle_drag_input(
                                state,
                                &server_in,
                                Some(&skip_command),
                                &allowed_dirs,
                                chunk,
                            )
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

/// Port of Go `isWarpTerminal` (macOS walks the process tree; the environment
/// check is the portable stand-in).
fn is_warp_terminal() -> bool {
    std::env::var("TERM_PROGRAM")
        .map(|program| program.eq_ignore_ascii_case("warpterminal"))
        .unwrap_or(false)
}

/// Absolute allowlist from `.trzsz.conf` (`AllowedAutoUploadDirs`), used to gate
/// drag & drop uploads.
fn auto_upload_dirs(config: &TrzszConfig) -> Vec<std::path::PathBuf> {
    config
        .allowed_auto_upload_dirs
        .as_deref()
        .map(|dirs| {
            dirs.split(';')
                .filter(|item| !item.trim().is_empty())
                .map(|item| {
                    let resolved = crate::proto::source_file::resolve_home_dir(item.trim());
                    std::path::absolute(&resolved).unwrap_or_else(|_| resolved.into())
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Handles one client input chunk with drag detection enabled.
///
/// Returns `true` when the chunk was taken over (either buffered as a possible
/// drop, or turned into an upload), mirroring Go's `sendInput` where dropped
/// paths are never forwarded to the server. `allowed_dirs` is the Go
/// `checkAutoUploadAllowed` allowlist; an empty list disables auto upload.
fn handle_drag_input(
    state: &Arc<Mutex<DragState>>,
    server_in: &SharedWriter,
    skip_command: Option<&Arc<Mutex<Option<String>>>>,
    allowed_dirs: &[std::path::PathBuf],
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
        let skip_command = skip_command.cloned();
        let allowed_dirs = allowed_dirs.to_vec();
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
            // Go `checkAutoUploadAllowed`: a drop outside the allowlist is not
            // uploaded and the paths are not typed into the server either.
            let absolute = |file: &str| {
                std::path::absolute(file).unwrap_or_else(|_| std::path::PathBuf::from(file))
            };
            let permitted = !allowed_dirs.is_empty()
                && info.files.iter().all(|file| {
                    let path = absolute(file);
                    allowed_dirs
                        .iter()
                        .any(|dir| is_path_within_dir(&path, dir))
                });
            if !permitted {
                let _ = crate::tracelog::write_log(
                    format!(
                        "auto upload rejected: {}",
                        if allowed_dirs.is_empty() {
                            "no allowed directories configured".to_string()
                        } else {
                            info.files.join(", ")
                        }
                    )
                    .as_bytes(),
                    "error",
                );
                if let Ok(mut writer) = server_in.lock() {
                    let _ = writer.write_all(&buffer);
                    let _ = writer.flush();
                }
                return;
            }
            let command_line = drag_upload_command(&command, info.has_dir);
            let upload = format!("{command_line}\r");
            let upload = crate::tracelog::write_log(upload.as_bytes(), "upload");
            if let Some(skip) = skip_command.as_ref()
                && let Ok(mut slot) = skip.lock()
            {
                // Go `skipUploadCommand` + `currentUploadCommand`: the server
                // echoes the command, that echo must not reach the terminal.
                *slot = Some(command_line.clone());
            }
            // Go `uploadDragFiles`: inside `tmux -CC` everything travels as
            // `send` commands, and the extra blocks need their acks.
            let (interrupt, upload) = if info.tmux_pane_id.is_empty() {
                (vec![0x03], upload.into_owned())
            } else {
                let pane = format!("%{}", info.tmux_pane_id.trim_start_matches('%'));
                let keys = crate::tmuxcc::convert_to_hex_strings(command_line.as_bytes());
                let mut upload = format!("send -t {pane} ");
                upload.push_str(&String::from_utf8_lossy(&keys));
                upload.push('\r');
                (
                    format!("send -t {pane} 0x3\r").into_bytes(),
                    upload.into_bytes(),
                )
            };
            if let Ok(mut writer) = server_in.lock() {
                // Ctrl-C first, so a running trz / tsz is cancelled.
                let _ = writer.write_all(&interrupt);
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
        // The payload matters: a rewritten byte here (a `0x7f` that turns into
        // `0x08`) shows up in the peer's key bindings, not as a transfer error.
        debug_log(&format!(
            "pty-write {}: {:?}",
            buf.len(),
            String::from_utf8_lossy(buf)
        ));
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
        // Real paths, since `upload_files` validates them like Go.
        let dir = std::env::temp_dir();
        let a = dir.join("trzsz-upload-a.txt");
        let b = dir.join("trzsz-upload-b.txt");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let (a, b) = (
            a.to_string_lossy().into_owned(),
            b.to_string_lossy().into_owned(),
        );
        filter
            .upload_files(vec![a.clone(), b.clone()])
            .expect("queue uploads");
        assert_eq!(
            filter.config_for_trigger().default_upload_path.as_deref(),
            Some(format!("{a};{b}").as_str())
        );
        // Consumed once.
        assert!(filter.config_for_trigger().default_upload_path.is_none());
        let _ = std::fs::remove_file(&a);
        let _ = std::fs::remove_file(&b);
    }

    #[test]
    fn auto_upload_allowlist_is_enforced() {
        let mut filter = filter();
        let dir = std::env::temp_dir();
        let inside = dir.join("trzsz-allowed.txt");
        std::fs::write(&inside, b"x").unwrap();

        // Nothing configured: auto upload is disabled, like Go.
        assert!(filter.check_auto_upload_allowed(&[]).is_err());

        filter.set_allowed_auto_upload_dirs(dir.to_string_lossy().into_owned());
        let inside = inside.to_string_lossy().into_owned();
        filter
            .check_auto_upload_allowed(std::slice::from_ref(&inside))
            .expect("inside the allowlist");

        let outside = std::path::Path::new(&inside)
            .parent()
            .and_then(|p| p.parent())
            .map(|p| p.join("escape.txt"))
            .unwrap_or_else(|| std::path::PathBuf::from("/escape.txt"));
        let err = filter
            .check_auto_upload_allowed(&[outside.to_string_lossy().into_owned()])
            .expect_err("outside the allowlist");
        assert!(err.message().contains("outside the allowed"), "{err}");

        // Relative paths are rejected outright.
        assert!(
            filter
                .check_auto_upload_allowed(&["relative.txt".to_string()])
                .is_err()
        );
        let _ = std::fs::remove_file(&inside);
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
        let allowed = vec![dir.clone()];

        let input = format!("{}\r", file.to_string_lossy());
        assert!(handle_drag_input(
            &state,
            &server_in,
            None,
            &allowed,
            input.as_bytes()
        ));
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
        assert!(!handle_drag_input(&state, &server_in, None, &[], b"ls\r"));
        assert!(written.lock().unwrap().is_empty());
    }

    struct RecordingWriter(Arc<StdMutex<Vec<u8>>>);

    #[test]
    fn a_partial_trigger_is_held_back_until_it_resolves() {
        // Ordinary output is forwarded as it arrives.
        assert_eq!(trigger_tail_len(b"hello\r\n"), 0);
        assert_eq!(trigger_tail_len(b"date: 2026"), 0);
        // A suffix that is a prefix of the marker waits for the next read,
        // instead of leaking `::TRZSZ:TRAN` onto the screen. A lone `:` is not
        // held: prompts end with it.
        assert_eq!(trigger_tail_len(b"prompt:"), 0);
        assert_eq!(trigger_tail_len(b"x::"), 2);
        assert_eq!(trigger_tail_len(b"x::TRZSZ"), 7);
        assert_eq!(trigger_tail_len(b"x::TRZSZ:TRANSFER"), TRIGGER.len() - 1);
    }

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
