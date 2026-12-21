//! The `trzsz` wrapper: run a command in a pty and inject trzsz client
//! behaviour when the child prints a `::TRZSZ:TRANSFER:` trigger.
//!
//! The stream pump itself lives in [`crate::filter`] (Go `TrzszFilter`); this
//! module keeps the CLI entry point, the trigger parser and the client side of
//! a transfer.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::cli::TrzszArgs;
use crate::config::{TrzszConfig, read_trzsz_config};
use crate::filter::{FilterOptions, TrzszFilter};
use crate::progress::TextProgressBar;
use crate::proto::error::TrzszError;
use crate::proto::source_file::{check_paths_readable, format_saved_files};
use crate::proto::transfer::Transfer;
use crate::proto::version::TrzszVersion;
use crate::pty::PtySession;

pub(crate) const TRIGGER: &[u8] = b"::TRZSZ:TRANSFER:";

/// A writer shared between the stdin pump and the transfer thread.
struct SharedWriter(Arc<Mutex<Box<dyn Write + Send>>>);

impl Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut writer = self.0.lock().expect("pty writer lock");
        writer.write_all(buf)?;
        writer.flush()?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut writer = self.0.lock().expect("pty writer lock");
        writer.flush()
    }
}

/// Parsed `::TRZSZ:TRANSFER:<mode>:<version>:<unique id>:<port>` trigger
/// (Go `trzszTrigger` + `detectTrzsz`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trigger {
    pub mode: char,
    pub version: TrzszVersion,
    pub unique_id: String,
    pub port: u16,
    /// Go: `uniqueID == "1"` or a 13 digit id ending in `10`.
    pub win_server: bool,
    /// tmux control mode wrapper, e.g. `%output %3 ` (empty outside `-CC`).
    pub tmux_prefix: String,
    /// tmux pane id, e.g. `%3` (empty outside `-CC`).
    pub tmux_pane_id: String,
}

/// Port of Go `tmuxControlModeRegexp`:
/// `((%output( %\d+ ))|(%extended-output( %\d+ )\d+ .*: )).*::TRZSZ:TRANSFER:`.
///
/// Returns the tmux prefix that wraps each output line and the pane id.
pub fn tmux_control_prefix(output: &[u8]) -> Option<(String, String)> {
    let idx = find_last(output, TRIGGER)?;
    let head = &output[..idx];
    // Walk back to the start of the line that carries the trigger.
    let line_start = head
        .iter()
        .rposition(|&b| b == b'\n' || b == b'\r')
        .map(|pos| pos + 1)
        .unwrap_or(0);
    let line = &output[line_start..idx];
    let text = String::from_utf8_lossy(line).into_owned();

    if let Some(rest) = text.strip_prefix("%output ") {
        let pane = rest.split_whitespace().next()?;
        if !pane.starts_with('%') {
            return None;
        }
        return Some((format!("%output {pane} "), pane.to_string()));
    }
    if let Some(rest) = text.strip_prefix("%extended-output ") {
        let pane = rest.split_whitespace().next()?;
        if !pane.starts_with('%') {
            return None;
        }
        return Some((format!("%extended-output {pane} 0 : "), pane.to_string()));
    }
    None
}

/// Port of Go `detectTrzsz` trigger parsing (without tmux control mode).
pub fn parse_trigger(output: &[u8]) -> Option<Trigger> {
    let idx = find_last(output, TRIGGER)?;
    let rest = &output[idx + TRIGGER.len()..];
    let end = rest
        .iter()
        .position(|&b| b == b'\r' || b == b'\n')
        .unwrap_or(rest.len());
    let line = String::from_utf8_lossy(&rest[..end]);
    let mut fields = line.split(':');

    let mode = fields.next()?.chars().next()?;
    if !matches!(mode, 'S' | 'R' | 'D' | 'F') {
        return None;
    }
    let version = TrzszVersion::parse(fields.next()?).ok()?;
    let unique_id = fields
        .next()
        .map(|id| id.trim().to_string())
        .unwrap_or_default();
    // A multiplexer pads the line to the pane width (zellij does) and may follow
    // it with escapes, so take the leading digits instead of parsing the field.
    let port = fields
        .next()
        .and_then(|field| {
            field
                .chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse()
                .ok()
        })
        .unwrap_or(0);
    let win_server = unique_id == "1" || (unique_id.len() == 13 && unique_id.ends_with("10"));
    let (tmux_prefix, tmux_pane_id) = tmux_control_prefix(output).unzip();

    Some(Trigger {
        mode,
        version,
        unique_id,
        port,
        win_server,
        tmux_prefix: tmux_prefix.unwrap_or_default(),
        tmux_pane_id: tmux_pane_id.unwrap_or_default(),
    })
}

pub(crate) fn find_last(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if haystack.len() < needle.len() {
        return None;
    }
    (0..=haystack.len() - needle.len())
        .rev()
        .find(|&i| &haystack[i..i + needle.len()] == needle)
}

/// Where downloads go: the test hook, then `~/.trzsz.conf`, then the cwd (Go
/// asks through zenity/promptui).
fn download_dir(config: &TrzszConfig) -> PathBuf {
    if let Some(dir) = std::env::var_os("TRZSZ_WRAPPER_DOWNLOAD_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = &config.default_download_path {
        return PathBuf::from(crate::proto::source_file::resolve_home_dir(dir));
    }
    // Go `chooseDownloadPath`: ask the user, then fall back to the cwd.
    if let Some(dir) = crate::chooser::choose_download_dir() {
        return PathBuf::from(dir);
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// What to upload: the test hook, then `~/.trzsz.conf`'s `DefaultUploadPath`,
/// then whatever the library caller queued (`TrzszFilter::upload_files`).
fn upload_paths(config: &TrzszConfig) -> Vec<String> {
    if let Ok(value) = std::env::var("TRZSZ_WRAPPER_UPLOAD_FILES") {
        return value
            .split(';')
            .filter(|item| !item.is_empty())
            .map(|item| item.to_string())
            .collect();
    }
    match &config.default_upload_path {
        Some(path) => path
            .split(';')
            .filter(|item| !item.is_empty())
            .map(crate::proto::source_file::resolve_home_dir)
            .collect(),
        None => Vec::new(),
    }
}

/// Go `trigger.version.compare(&trzszVersion{1, 1, 3}) > 0`: newer servers ask
/// before stopping, older ones stop immediately.
pub(crate) fn should_ask_before_stop(version: &TrzszVersion) -> bool {
    version.compare(&TrzszVersion::new(1, 1, 3)) == std::cmp::Ordering::Greater
}

/// One client-side transfer (Go `TrzszFilter.downloadFiles` / `uploadFiles`).
pub fn run_client(
    transfer: &mut Transfer,
    trigger: &Trigger,
    config: &TrzszConfig,
) -> Result<String, TrzszError> {
    // Whatever happens, hand the client terminal back at the end: the progress
    // bar hid the cursor and owned the row, and Go's teardown (`resetProgressBar`
    // plus the terminal restore) is what a multiplexer expects to see.
    let _terminal = ClientTerminalGuard;
    // The download directory is resolved before the handshake, like Go's
    // `downloadFiles` (chooseDownloadPath → sendAction → recvConfig): asking the
    // user for a folder while the server already waits for `#NUM` makes the
    // transfer look hung, and a slow dialog lets the peer time out.
    let download_path = (trigger.mode == 'S').then(|| download_dir(config));
    // Uploads need the file list before the handshake, because a cancelled
    // dialog is advertised as `confirm=false` (Go `uploadFiles`).
    let upload = if trigger.mode == 'S' {
        None
    } else {
        let mut paths = upload_paths(config);
        if paths.is_empty() {
            // Go `chooseUploadPaths`: no configured list means ask the user.
            paths = crate::chooser::choose_upload_paths(trigger.mode == 'D').unwrap_or_default();
        }
        if paths.is_empty() {
            transfer.send_action(false, Some(&trigger.version), trigger.win_server)?;
            return Err(TrzszError::simple("No files specified to upload"));
        }
        Some(paths)
    };

    // The pickers above ran while the terminal still belonged to the user; from
    // here on the protocol owns the stream (Go's `filter.transfer` is set for the
    // same stretch, and pausing it across the dialog is what froze the session).
    transfer.control().set_accepting(true);
    transfer.send_action(true, Some(&trigger.version), trigger.win_server)?;
    debug_step("ACT sent");
    let transfer_config = transfer.recv_config()?;
    debug_step("CFG received");

    // Go `createProgressBar(config.Quiet, config.TmuxPaneColumns)`.
    if !transfer_config.quiet {
        let columns = crossterm::terminal::size()
            .map(|(cols, _)| i32::from(cols))
            .unwrap_or(80);
        transfer.set_progress(Box::new(TextProgressBar::new(
            Box::new(std::io::stdout()),
            columns,
            transfer_config.tmux_pane_columns,
            "",
            config.progress_color_pair.as_deref().unwrap_or(""),
        )));
    }

    if trigger.mode == 'S' {
        let path = download_path.unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let names = transfer.recv_files(&path)?;
        let message = format_saved_files(&names, &path.to_string_lossy());
        transfer.client_exit(&message)?;
        // Never rely on the server's message to clear the bar: it may be
        // swallowed while this thread is still winding down.
        transfer.erase_progress();
        return Ok(message);
    }

    let directory = trigger.mode == 'D';
    let mut paths = upload.unwrap_or_default();
    if paths.is_empty() && !transfer_config.client_files.is_empty() {
        paths = transfer_config.client_files.clone();
    }
    let mut files = check_paths_readable(&paths, directory)?;
    debug_step("paths checked");
    let names = transfer.send_files(&mut files)?;
    debug_step("files sent");
    let message = format_saved_files(&names, "");
    transfer.client_exit(&message)?;
    transfer.erase_progress();
    Ok(message)
}

/// Puts the client terminal back when the transfer ends, by any path.
struct ClientTerminalGuard;

impl Drop for ClientTerminalGuard {
    fn drop(&mut self) {
        use std::io::Write;
        let mut out = std::io::stdout();
        let _ = out.write_all(crate::proto::transfer::CLIENT_TERM_RESTORE);
        let _ = out.flush();
    }
}

/// Port of Go `TrzszMain` for the wrapper (`trzsz.go` + `filter.go`).
pub fn trzsz_main(args: TrzszArgs) -> i32 {
    // Go `options.DetectTraceLog`: arm the in-band `<ENABLE_TRZSZ_TRACE_LOG>`
    // detector; the log itself starts when the server sends that token.
    if args.tracelog {
        crate::tracelog::global().arm();
    }
    // Go `filter.readTrzszConfig()`: `~/.trzsz.conf` supplies default paths and
    // the progress colours; explicit settings win over the file.
    let (config, warnings) = read_trzsz_config();
    for warning in &warnings {
        eprintln!("Warning: {warning}");
    }

    // Go `checkTmux`: in a plain tmux pane the status line has to stop redrawing
    // (it would trample the progress bar); its interval is restored on exit.
    let tmux_info = match crate::tmux::check_tmux() {
        Ok(info) => info,
        Err(e) => {
            eprintln!("trzsz: {e}");
            return -3;
        }
    };
    if tmux_info.mode == crate::tmux::TmuxMode::Normal {
        let interval = crate::tmux::get_tmux_status_interval();
        crate::tmux::set_tmux_status_interval("0");
        crate::console::push_on_exit(move || {
            crate::tmux::set_tmux_status_interval(&interval);
        });
    }

    // Console queries only make sense when we own a terminal; in tests and
    // scripts stdin/stdout are pipes.
    let has_terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let (cols, rows) = if has_terminal {
        crossterm::terminal::size().unwrap_or((80, 24))
    } else {
        (80, 24)
    };
    let mut pty = match PtySession::spawn(&args.name, &args.args, cols, rows) {
        Ok(pty) => pty,
        Err(e) => {
            eprintln!("trzsz: {e}");
            return 1;
        }
    };

    let raw = has_terminal && crossterm::terminal::enable_raw_mode().is_ok();
    let writer: Arc<Mutex<Box<dyn Write + Send>>> = match pty.take_writer() {
        Some(writer) => Arc::new(Mutex::new(writer)),
        None => {
            if raw {
                let _ = crossterm::terminal::disable_raw_mode();
            }
            return 1;
        }
    };
    let Some(reader) = pty.take_reader() else {
        if raw {
            let _ = crossterm::terminal::disable_raw_mode();
        }
        return 1;
    };

    // Relay mode (`-r`): no client behaviour, just forward, rewrite the
    // handshake and reset to standby after each transfer (Go `NewTrzszRelay`).
    if args.relay {
        if args.tracelog {
            crate::tracelog::global().arm();
        }
        let tmux_mode = match tmux_info.mode {
            crate::tmux::TmuxMode::Normal => crate::relay::TmuxMode::Normal,
            crate::tmux::TmuxMode::Control => crate::relay::TmuxMode::Control,
            crate::tmux::TmuxMode::NoTmux => crate::relay::TmuxMode::NoTmux,
        };
        let relay = crate::relay::TrzszRelay::new(tmux_mode, tmux_info.pane_width);
        relay.run(
            Box::new(std::io::stdin()),
            Box::new(std::io::stdout()),
            Box::new(SharedWriter(Arc::clone(&writer))),
            Box::new(reader),
        );
        // Go `handleSignal(pty, nil)`: SIGTERM terminates the wrapped command.
        install_kill_handler(pty.control());
        if has_terminal {
            spawn_resize_poller(pty.control(), None);
        }
        // Go's `pty.Wait` + `Close`: wait for the child, then release the pty so
        // the pump's reader sees EOF (required on Windows).
        let code = pty.wait();
        pty.control().close();
        if tmux_info.mode != crate::tmux::TmuxMode::NoTmux {
            crate::tmux::tmux_refresh_client();
        }
        if raw {
            let _ = crossterm::terminal::disable_raw_mode();
        }
        crate::console::cleanup_on_exit();
        return code;
    }

    // Client mode: the reusable filter object drives the pty (Go `TrzszMain`
    // builds the same `TrzszFilter`).
    let options = FilterOptions {
        detect_trace_log: args.tracelog,
        enable_zmodem: args.zmodem,
        enable_drag_file: args.dragfile,
        enable_osc52: args.osc52,
        terminal_columns: if tmux_info.pane_width > 0 {
            tmux_info.pane_width as u16
        } else {
            cols
        },
        // Same 20 second deadline as `trz --timeout` default: the wrapper has
        // no flag of its own, and waiting forever is never the right answer.
        timeout: std::time::Duration::from_secs(20),
    };
    let mut filter = TrzszFilter::new(
        Box::new(std::io::stdin()),
        Box::new(std::io::stdout()),
        Box::new(SharedWriter(Arc::clone(&writer))),
        Box::new(reader),
        options,
    )
    .with_config(config);
    // Go `handleSignal(pty, filter)`: SIGTERM terminates the child, SIGINT
    // stops a running transfer instead of killing `trzsz`.
    let control = pty.control();
    install_kill_handler(Arc::clone(&control));
    install_stop_handler(filter.control_handle());
    if has_terminal {
        spawn_resize_poller(Arc::clone(&control), Some(filter.columns_handle()));
    }
    // A watcher waits for the child and then closes the pty, which is what ends
    // the output pump (on Windows only the close produces EOF).
    let exit_watcher = std::thread::spawn(move || {
        let code = control.wait();
        control.close();
        code
    });
    let result = filter.run();
    let _ = result;
    filter.reset_terminal();
    let code = exit_watcher.join().unwrap_or(-1);
    if tmux_info.mode != crate::tmux::TmuxMode::NoTmux {
        crate::tmux::tmux_refresh_client();
    }
    if raw {
        let _ = crossterm::terminal::disable_raw_mode();
    }
    crate::console::cleanup_on_exit();
    code
}

/// Port of Go `handleSignal`'s SIGTERM branch: terminate the wrapped command.
fn install_kill_handler(control: Arc<dyn crate::pty::PtyControl>) {
    std::thread::spawn(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        if ctrlc::set_handler(move || {
            let _ = tx.send(());
        })
        .is_err()
        {
            return;
        }
        // The first signal terminates the child; later ones are ignored.
        if rx.recv().is_ok() {
            control.kill();
        }
    });
}

/// Port of Go `handleSignal`'s SIGINT branch: stop the transfer, keep running.
fn install_stop_handler(control: Arc<Mutex<Option<Arc<crate::proto::TransferControl>>>>) {
    std::thread::spawn(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        // `set_handler` may already be taken by the kill handler; that one wins
        // and the child gets terminated instead (Go installs both, and a Ctrl-C
        // inside a raw-mode pty never reaches us anyway).
        if ctrlc::set_handler(move || {
            let _ = tx.send(());
        })
        .is_err()
        {
            return;
        }
        while rx.recv().is_ok() {
            if let Ok(slot) = control.lock()
                && let Some(control) = slot.as_ref()
            {
                control.stop(false, std::time::Duration::ZERO);
            }
        }
    });
}

fn spawn_resize_poller(
    control: Arc<dyn crate::pty::PtyControl>,
    columns: Option<crate::progress::ColumnsHandle>,
) {
    std::thread::spawn(move || {
        let mut last = crossterm::terminal::size().ok();
        let publish = |cols: u16| {
            if let Some(handle) = columns.as_ref() {
                handle.store(i32::from(cols), std::sync::atomic::Ordering::SeqCst);
            }
        };
        if let Some((cols, _rows)) = last {
            publish(cols);
        }
        loop {
            std::thread::sleep(Duration::from_millis(200));
            let size = crossterm::terminal::size().ok();
            if size.is_some() && size != last {
                last = size;
                if let Some((cols, rows)) = size {
                    // Go `pty.OnResize(filter.SetTerminalColumns)`.
                    publish(cols);
                    control.resize(cols, rows);
                }
            }
        }
    });
}

/// Trace a step of `run_client` when `TRZSZ_DEBUG` is set.
pub(crate) fn debug_step(step: &str) {
    crate::filter::debug_log(&format!("client: {step}"));
}

#[cfg(test)]
mod trigger_tests {
    use super::parse_trigger;

    /// A multiplexer pads the line to the pane width and follows it with
    /// escapes — that is what zellij does, and it used to cost us the port.
    #[test]
    fn reads_the_tunnel_port_through_pane_padding() {
        let raw =
            b"\x1b[2;61H\x1b[m::TRZSZ:TRANSFER:R:1.2.8:9612962106400:44261                \x1b[?2";
        let trigger = parse_trigger(raw).expect("trigger");
        assert_eq!(trigger.mode, 'R');
        assert_eq!(trigger.unique_id, "9612962106400");
        assert_eq!(trigger.port, 44261, "the port must survive the padding");
    }

    #[test]
    fn a_plain_trigger_still_parses() {
        let trigger = parse_trigger(b"::TRZSZ:TRANSFER:S:1.2.8:1234567890123:0\r\n").expect("t");
        assert_eq!(trigger.mode, 'S');
        assert_eq!(trigger.port, 0);
    }
}
