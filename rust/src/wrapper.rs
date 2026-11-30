//! The `trzsz` wrapper: run a command in a pty and inject trzsz client
//! behaviour when the child prints a `::TRZSZ:TRANSFER:` trigger.
//!
//! P3 milestone version of Go's `TrzszFilter`: pass-through + transfer
//! handshake. Drag & drop, OSC52, the progress bar and tmux control mode land
//! in later steps.

use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::cli::TrzszArgs;
use crate::config::{TrzszConfig, read_trzsz_config};
use crate::progress::TextProgressBar;
use crate::proto::TransferControl;
use crate::proto::error::TrzszError;
use crate::proto::source_file::{check_paths_readable, format_saved_files};
use crate::proto::transfer::Transfer;
use crate::proto::version::TrzszVersion;
use crate::pty::PtySession;

const TRIGGER: &[u8] = b"::TRZSZ:TRANSFER:";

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
    let unique_id = fields.next().unwrap_or_default().to_string();
    let port = fields.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let win_server = unique_id == "1" || (unique_id.len() == 13 && unique_id.ends_with("10"));

    Some(Trigger {
        mode,
        version,
        unique_id,
        port,
        win_server,
    })
}

fn find_last(haystack: &[u8], needle: &[u8]) -> Option<usize> {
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
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// What to upload: the test hook, then `~/.trzsz.conf`'s `DefaultUploadPath`.
fn upload_paths(config: &TrzszConfig) -> Vec<String> {
    if let Ok(value) = std::env::var("TRZSZ_WRAPPER_UPLOAD_FILES") {
        return value
            .split(';')
            .filter(|item| !item.is_empty())
            .map(|item| item.to_string())
            .collect();
    }
    match &config.default_upload_path {
        Some(path) => vec![crate::proto::source_file::resolve_home_dir(path)],
        None => Vec::new(),
    }
}

/// Go `trigger.version.compare(&trzszVersion{1, 1, 3}) > 0`: newer servers ask
/// before stopping, older ones stop immediately.
fn should_ask_before_stop(version: &TrzszVersion) -> bool {
    version.compare(&TrzszVersion::new(1, 1, 3)) == std::cmp::Ordering::Greater
}

/// One client-side transfer (Go `TrzszFilter.downloadFiles` / `uploadFiles`).
pub fn run_client(
    transfer: &mut Transfer,
    trigger: &Trigger,
    config: &TrzszConfig,
) -> Result<String, TrzszError> {
    // Uploads need the file list before the handshake, because a cancelled
    // dialog is advertised as `confirm=false` (Go `uploadFiles`).
    let upload = if trigger.mode == 'S' {
        None
    } else {
        let paths = upload_paths(config);
        if paths.is_empty() {
            transfer.send_action(false, Some(&trigger.version), trigger.win_server)?;
            return Err(TrzszError::simple("No files specified to upload"));
        }
        Some(paths)
    };

    transfer.send_action(true, Some(&trigger.version), trigger.win_server)?;
    let transfer_config = transfer.recv_config()?;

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
        let path = download_dir(config);
        let names = transfer.recv_files(&path)?;
        let message = format_saved_files(&names, &path.to_string_lossy());
        transfer.client_exit(&message)?;
        return Ok(message);
    }

    let directory = trigger.mode == 'D';
    let mut paths = upload.unwrap_or_default();
    if paths.is_empty() && !transfer_config.client_files.is_empty() {
        paths = transfer_config.client_files.clone();
    }
    let mut files = check_paths_readable(&paths, directory)?;
    let names = transfer.send_files(&mut files)?;
    let message = format_saved_files(&names, "");
    transfer.client_exit(&message)?;
    Ok(message)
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
    let Some(mut reader) = pty.take_reader() else {
        if raw {
            let _ = crossterm::terminal::disable_raw_mode();
        }
        return 1;
    };

    // Relay mode (`-r`): no client behaviour, just forward and rewrite the
    // handshake (Go `NewTrzszRelay`).
    if args.relay {
        let pty_writer = Box::new(SharedWriter(Arc::clone(&writer)));
        crate::relay::run_relay(
            Box::new(std::io::stdin()),
            Box::new(std::io::stdout()),
            pty_writer,
            Box::new(reader),
            crate::relay::TmuxMode::NoTmux,
            0,
        );
        if has_terminal {
            spawn_resize_poller(pty.master_handle());
        }
        let code = pty.wait();
        if raw {
            let _ = crossterm::terminal::disable_raw_mode();
        }
        return code;
    }

    // Set while a transfer is running: the pty output and client input are
    // protocol traffic (and the Ctrl-C prompt) then.
    let active: Arc<Mutex<Option<crossbeam_channel::Sender<Vec<u8>>>>> = Arc::new(Mutex::new(None));
    let active_control: Arc<Mutex<Option<Arc<TransferControl>>>> = Arc::new(Mutex::new(None));
    spawn_stdin_pump(Arc::clone(&writer), Arc::clone(&active_control));
    if has_terminal {
        spawn_resize_poller(pty.master_handle());
    }

    let mut stdout = std::io::stdout();
    let mut buf = vec![0u8; 16 * 1024];
    let mut tail: Vec<u8> = Vec::new();
    // Go `options.EnableOSC52`: pull OSC52 sequences out of the output.
    let mut osc52 = args.osc52.then(crate::osc52::Osc52Detector::new);
    let mut worker: Option<std::thread::JoinHandle<Result<String, TrzszError>>> = None;

    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let chunk = &buf[..n];
        if let Some(detector) = osc52.as_mut() {
            detector.detect(chunk);
        }

        if let Some(sender) = active.lock().expect("active lock").clone() {
            if sender.send(chunk.to_vec()).is_err() {
                break;
            }
            // Finish the hand-off once the client thread is done.
            if worker.as_ref().is_some_and(|handle| handle.is_finished())
                && let Some(handle) = worker.take()
            {
                let result = handle
                    .join()
                    .unwrap_or_else(|_| Err(TrzszError::simple("client transfer thread panicked")));
                *active.lock().expect("active lock") = None;
                *active_control.lock().expect("control lock") = None;
                if let Err(e) = result {
                    let _ = stdout.write_all(format!("\r\ntrzsz: {e}\r\n").as_bytes());
                    let _ = stdout.flush();
                }
            }
            continue;
        }

        let mut search = tail.clone();
        search.extend_from_slice(chunk);
        if let Some(trigger) = parse_trigger(&search) {
            let trigger_at = find_last(&search, TRIGGER).unwrap_or(search.len());
            let _ = stdout.write_all(&search[..trigger_at]);
            let _ = stdout.flush();
            tail.clear();

            let mut transfer = Transfer::new(Box::new(SharedWriter(Arc::clone(&writer))));
            transfer.prompt_ask_stop = should_ask_before_stop(&trigger.version);
            let control = transfer.control();
            control.set_prompt_output(Box::new(std::io::stdout()));
            *active_control.lock().expect("control lock") = Some(control);
            *active.lock().expect("active lock") = Some(transfer.buffer_sender());
            let client_config = config.clone();
            worker = Some(std::thread::spawn(move || {
                run_client(&mut transfer, &trigger, &client_config)
            }));
            continue;
        }

        let out = crate::tracelog::write_log(chunk, "svrout");
        let _ = stdout.write_all(&out);
        let _ = stdout.flush();

        tail.extend_from_slice(chunk);
        if tail.len() > 256 {
            let drain = tail.len() - 256;
            tail.drain(..drain);
        }
    }

    if let Some(handle) = worker.take() {
        let _ = handle.join();
    }
    let code = pty.wait();
    if raw {
        let _ = crossterm::terminal::disable_raw_mode();
    }
    code
}

fn spawn_stdin_pump(
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    active_control: Arc<Mutex<Option<Arc<TransferControl>>>>,
) {
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 8192];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    // Go `filter.handleClientInput` while a transfer is active.
                    if let Some(control) = active_control.lock().expect("control lock").clone() {
                        control.handle_client_input(&buf[..n]);
                        continue;
                    }
                    let buf = crate::tracelog::write_log(&buf[..n], "stdin");
                    let mut writer = writer.lock().expect("pty writer lock");
                    if writer.write_all(&buf).is_err() {
                        return;
                    }
                    let _ = writer.flush();
                }
            }
        }
    });
}

/// Port of the window resize forwarding (Go `pty.OnResize`).
fn spawn_resize_poller(master: crate::pty::MasterHandle) {
    std::thread::spawn(move || {
        let mut last = crossterm::terminal::size().ok();
        loop {
            std::thread::sleep(Duration::from_millis(200));
            let size = crossterm::terminal::size().ok();
            if size.is_some() && size != last {
                last = size;
                if let Some((cols, rows)) = size {
                    crate::pty::resize(&master, cols, rows);
                }
            }
        }
    });
}
