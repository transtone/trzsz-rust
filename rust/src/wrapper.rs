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

/// Where downloads go (Go asks through zenity/promptui).
fn download_dir() -> PathBuf {
    std::env::var_os("TRZSZ_WRAPPER_DOWNLOAD_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// What to upload (Go asks through zenity/promptui).
fn upload_paths() -> Vec<String> {
    std::env::var("TRZSZ_WRAPPER_UPLOAD_FILES")
        .map(|value| {
            value
                .split(';')
                .filter(|item| !item.is_empty())
                .map(|item| item.to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// One client-side transfer (Go `TrzszFilter.downloadFiles` / `uploadFiles`).
pub fn run_client(transfer: &mut Transfer, trigger: &Trigger) -> Result<String, TrzszError> {
    // Uploads need the file list before the handshake, because a cancelled
    // dialog is advertised as `confirm=false` (Go `uploadFiles`).
    let upload = if trigger.mode == 'S' {
        None
    } else {
        let paths = upload_paths();
        if paths.is_empty() {
            transfer.send_action(false, Some(&trigger.version), trigger.win_server)?;
            return Err(TrzszError::simple("No files specified to upload"));
        }
        Some(paths)
    };

    transfer.send_action(true, Some(&trigger.version), trigger.win_server)?;
    let config = transfer.recv_config()?;

    if trigger.mode == 'S' {
        let path = download_dir();
        let names = transfer.recv_files(&path)?;
        let message = format_saved_files(&names, &path.to_string_lossy());
        transfer.client_exit(&message)?;
        return Ok(message);
    }

    let directory = trigger.mode == 'D';
    let mut paths = upload.unwrap_or_default();
    if paths.is_empty() && !config.client_files.is_empty() {
        paths = config.client_files.clone();
    }
    let mut files = check_paths_readable(&paths, directory)?;
    let names = transfer.send_files(&mut files)?;
    let message = format_saved_files(&names, "");
    transfer.client_exit(&message)?;
    Ok(message)
}

/// Port of Go `TrzszMain` for the wrapper (`trzsz.go` + `filter.go`).
pub fn trzsz_main(args: TrzszArgs) -> i32 {
    if args.relay {
        eprintln!("trzsz: relay mode is not implemented yet");
        return 1;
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

    spawn_stdin_pump(Arc::clone(&writer));
    if has_terminal {
        spawn_resize_poller(pty.master_handle());
    }

    let mut stdout = std::io::stdout();
    let mut buf = vec![0u8; 16 * 1024];
    let mut tail: Vec<u8> = Vec::new();
    // Set while a transfer is running: the pty output is protocol traffic then.
    let active: Arc<Mutex<Option<crossbeam_channel::Sender<Vec<u8>>>>> = Arc::new(Mutex::new(None));
    let mut worker: Option<std::thread::JoinHandle<Result<String, TrzszError>>> = None;

    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let chunk = &buf[..n];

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
            *active.lock().expect("active lock") = Some(transfer.buffer_sender());
            worker = Some(std::thread::spawn(move || {
                run_client(&mut transfer, &trigger)
            }));
            continue;
        }

        let _ = stdout.write_all(chunk);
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

fn spawn_stdin_pump(writer: Arc<Mutex<Box<dyn Write + Send>>>) {
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 8192];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    let mut writer = writer.lock().expect("pty writer lock");
                    if writer.write_all(&buf[..n]).is_err() {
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
