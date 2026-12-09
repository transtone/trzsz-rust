//! CLI entry points, ported from `trzsz/trz.go`, `trzsz/tsz.go` and the
//! client side of `trzsz/filter.go` (`TrzMain` / `TszMain`).
//!
//! The server side draws no progress bar (Go only does that on the client, where
//! the output goes to the user terminal and not to the protocol stream).

use std::io::{Read, Write};

use crate::cli::{BaseArgs, Compress, TrzArgs, TszArgs};
use crate::console;
use crate::proto::TrzszError;
use crate::proto::escape::get_escape_chars;
use crate::proto::source_file::{
    check_duplicate_names, check_path_writable, check_paths_readable, format_saved_files,
};
use crate::proto::transfer::{SendConfigOptions, Transfer};
use crate::version::VERSION;

/// Tunnel listener for this process, if enabled.
///
/// The tunnel moves the protocol onto a TCP stream (much faster than the
/// terminal), but our implementation still hangs against a real peer, so it is
/// opt-in for now: without a port in the trigger the client keeps using the
/// plain stream, which interoperates correctly.
///
/// Enable with `TRZSZ_TUNNEL=1`. See `tests/tunnel.rs` and RUST_PORT_PLAN.md.
/// Tunnel listener for this process.
///
/// The tunnel moves the protocol onto a TCP stream (a real speedup over the
/// terminal) and is enabled unless `TRZSZ_TUNNEL=0` says otherwise. Clients
/// without a tunnel connector simply ignore the advertised port, so this only
/// affects peers that can dial through the session (tssh does).
///
/// Verified against the Go client library in both directions, 200 KB and 2 MB:
/// see `tests/tunnel.rs` and RUST_PORT_PLAN.md.
fn tunnel_listener() -> Option<(std::net::TcpListener, u16)> {
    let disabled = matches!(
        std::env::var("TRZSZ_TUNNEL").as_deref(),
        Ok("0") | Ok("false") | Ok("no")
    );
    if disabled {
        return None;
    }
    Transfer::listen_for_tunnel()
}

/// Port of Go `baseArgs` → `sendConfig` knobs.
fn send_config_options(
    base: &BaseArgs,
    binary: bool,
    escape_chars: Vec<[u8; 2]>,
    client_files: Vec<String>,
) -> SendConfigOptions {
    SendConfigOptions {
        quiet: base.quiet || base.fork,
        binary,
        directory: base.directory,
        overwrite: base.overwrite,
        fork: base.fork,
        bufsize: base.bufsize.0,
        timeout: i64::from(base.timeout),
        compress: match base.compress {
            Compress::Auto => 0,
            Compress::Yes => 1,
            Compress::No => 2,
        },
        escape_chars,
        client_files,
    }
}

/// Print the `::TRZSZ:TRANSFER:...` trigger line and flush it (Go writes it to
/// stdout in both `TrzMain` and `TszMain`).
fn print_trigger(mode: &str, unique_id: i128, port: u16) {
    print!("\x1b[s::TRZSZ:TRANSFER:{mode}:{VERSION}:{unique_id:013}:{port}\r\n");
    let _ = std::io::stdout().flush();
}

/// Go `(time.Now().UnixMilli() % 10e10) * 100`, plus the per-platform offsets.
fn unique_id(windows: bool) -> i128 {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i128)
        .unwrap_or(0);
    let mut id = (millis % 100_000_000_000) * 100;
    if windows {
        id += 10;
    }
    id
}

/// Forward stdin into the transfer buffer, like Go `wrapTransferInput`.
fn spawn_input_pump(transfer: &Transfer) {
    let sender = transfer.buffer_sender();
    std::thread::spawn(move || {
        crate::filter::debug_log("pump: started");
        let mut stdin = std::io::stdin();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => {
                    crate::filter::debug_log("pump: eof");
                    return;
                }
                Err(e) => {
                    crate::filter::debug_log(&format!("pump: error {e}"));
                    return;
                }
                Ok(n) => {
                    crate::filter::debug_log(&format!("pump: read {n}"));
                    if sender.send(buf[..n].to_vec()).is_err() {
                        return;
                    }
                }
            }
        }
    });
}

/// Port of Go `setupVirtualTerminal` + `setupConsoleOutput` in `trz.go` /
/// `tsz.go`: only Windows needs the console dance.
fn install_console() {
    // Go's `SetAffectedByWindows` test hook, exposed as an env switch so the
    // Windows protocol quirks can be reproduced/disabled on demand.
    if let Ok(value) = std::env::var("TRZSZ_AFFECTED_BY_WINDOWS") {
        let affected = !matches!(value.trim(), "0" | "false" | "no");
        crate::proto::set_affected_by_windows(affected);
    }
    if cfg!(windows) {
        let _ = console::setup_virtual_terminal();
        console::setup_console_output();
    }
    if let Some(warning) = zellij_warning(
        std::env::var("ZELLIJ").ok(),
        std::env::var("ZELLIJ_SESSION_NAME").ok(),
    ) {
        eprintln!("{warning}");
    }
}

/// zellij feeds every pane byte through its own VT parser and re-renders it
/// (`zellij-server/src/panes/terminal_pane.rs` → `vt_parser::Parser::feed`); it
/// has no raw passthrough, so the terminal stream is not byte-transparent.
///
/// That is fine for the tunnel (data goes over TCP; only the short `ACT` / `CFG`
/// lines cross the pane, and those survive the re-render), which is why zellij
/// works with the tunnel on. Without one (`TRZSZ_TUNNEL=0`, or a client that
/// cannot dial) the transfer stalls, so say that up front instead of letting the
/// user wait for a timeout.
pub fn zellij_warning(zellij: Option<String>, session: Option<String>) -> Option<String> {
    let zellij = zellij?;
    let name = session
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| zellij.clone());
    Some(format!(
        "trzsz: running inside zellij (session {name}). zellij re-renders pane output, so the\r\n\
         terminal stream is not byte-transparent: transfers work through the tunnel\r\n\
         (the default), but stall if it is disabled (TRZSZ_TUNNEL=0) or the client\r\n\
         cannot dial it. In that case run trz / tsz outside zellij."
    ))
}

/// Port of Go `handleServerSignal`: SIGINT / SIGTERM stop the transfer instead
/// of killing the process.
fn handle_server_signal(transfer: &Transfer) {
    let handle = transfer.stop_handle();
    std::thread::spawn(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        if ctrlc::set_handler(move || {
            let _ = tx.send(());
        })
        .is_err()
        {
            return;
        }
        if rx.recv().is_ok() {
            handle.stop(false, std::time::Duration::ZERO);
        }
    });
}

/// Port of Go's `term.MakeRaw` guard in `trz.go` / `tsz.go`: the protocol needs
/// raw bytes, so a console must not line-buffer or echo them.
///
/// It is also the backstop for the terminal hand-back: everything we change
/// (`raw`, `?25l` cursor, `?7l` autowrap, `SGR` colours, the `\x1b[s` saved
/// cursor) is restored here in one place, once, on every exit path — normal
/// return, `?` error, panic unwinding or a signal that stops the transfer.
struct TerminalGuard {
    enabled: bool,
}

/// Set by `resetTerm` once it printed its own restore + message.
static TERM_RESTORED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl TerminalGuard {
    fn new() -> Self {
        let enabled = std::io::IsTerminal::is_terminal(&std::io::stdin())
            && crossterm::terminal::enable_raw_mode().is_ok();
        Self { enabled }
    }

    fn enabled(&self) -> bool {
        self.enabled
    }

    /// `resetTerm` already put the terminal back; nothing left to undo.
    fn mark_restored() {
        TERM_RESTORED.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The bytes the guard emits when `resetTerm` never got the chance: attributes
/// off, autowrap back on, cursor visible, saved cursor restored. Nothing here
/// moves text, so emitting it twice would still be harmless.
///
/// Windows also gets `?1049l`: `console::setup_console_output` enters the
/// alternate screen there. On Unix it must not be sent — inside tmux/zellij the
/// pane's parser would treat it as *its* alternate screen.
///
/// `?67l` resets DECBKM so the backarrow key sends `0x7f` (DEL) and not `0x08`
/// (BS, a multiplexer's `Ctrl-h` binding). The keyboard protocol flags are
/// cleared too: a shell that enabled the kitty protocol (`CSI > 1 u`) left the
/// terminal encoding every `Ctrl`/`Alt` key as `CSI 117;5u`, which the local
/// shell then reads as literal text.
#[cfg(windows)]
pub const TERM_HANDBACK: &[u8] =
    b"\x1b[0m\x1b[?7h\x1b[?25h\x1b[u\x1b[?1049l\x1b[?67l\x1b[<1u\x1b[=0;1u";
#[cfg(not(windows))]
pub const TERM_HANDBACK: &[u8] = b"\x1b[0m\x1b[?7h\x1b[?25h\x1b[u\x1b[?67l\x1b[<1u\x1b[=0;1u";

/// What is still owed to the terminal, empty when `resetTerm` ran.
fn handback_payload(already_restored: bool) -> &'static [u8] {
    if already_restored { b"" } else { TERM_HANDBACK }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.enabled {
            let _ = crossterm::terminal::disable_raw_mode();
        }
        let restored = TERM_RESTORED.swap(true, std::sync::atomic::Ordering::SeqCst);
        let payload = handback_payload(restored);
        if payload.is_empty() {
            return;
        }
        use std::io::Write;
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(payload);
        let _ = stdout.flush();
    }
}

/// Runs Go's `cleanupOnExit` when `main` returns.
struct ExitGuard;

impl Drop for ExitGuard {
    fn drop(&mut self) {
        console::cleanup_on_exit();
    }
}

/// Port of Go `TrzMain`.
pub fn trz_main(mut args: TrzArgs) -> i32 {
    let _guard = ExitGuard;
    args.base.normalize();
    install_console();
    // Created before anything can fail: `install_console` already enters the
    // Windows alternate screen, so an early `return` without this guard would
    // leave the console on a screen the user cannot leave.
    let _guard = TerminalGuard::new();

    if args.base.fork {
        match crate::fork::fork_to_background() {
            Ok(true) => return 0,
            Ok(false) => {}
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        }
    }

    let path = match std::path::absolute(&args.path) {
        Ok(path) => path,
        Err(e) => {
            eprintln!("Get absolute path of [{}] failed: {e}\r", args.path);
            return -1;
        }
    };
    let path_str = path.to_string_lossy().into_owned();
    if let Err(e) = check_path_writable(&path_str) {
        eprintln!("{e}");
        return -2;
    }

    if args.base.binary && cfg!(windows) {
        println!("Binary upload on Windows is not supported, auto switch to base64 mode.");
        args.base.binary = false;
    }

    let mode = if !args.files.is_empty() {
        "F"
    } else if args.base.directory {
        "D"
    } else {
        "R"
    };
    let id = unique_id(cfg!(windows));
    let tunnel = tunnel_listener();

    // Raw mode goes on *before* the trigger is printed: the client answers the
    // trigger immediately, and a console with echo still on would echo that
    // answer back into our protocol stream. Go's `MakeRaw` runs one line later
    // and gets away with it only through the junk tolerance of `recvCheck`.
    print_trigger(
        mode,
        id,
        tunnel.as_ref().map(|(_, port)| *port).unwrap_or(0),
    );

    let mut transfer = Transfer::new(Box::new(std::io::stdout()));
    // Leave raw mode before the final message, like Go's `resetTerm` does
    // with `term.Restore`, or the message staircases and the prompt sticks to
    // the last line.
    if _guard.enabled() {
        transfer.set_term_restore(|| {
            let _ = crossterm::terminal::disable_raw_mode();
            TerminalGuard::mark_restored();
        });
    }
    spawn_input_pump(&transfer);
    handle_server_signal(&transfer);
    if let Some((listener, port)) = tunnel {
        transfer.accept_on_tunnel(listener, &format!("{id:013}"), port);
    }

    let escape_chars = if args.base.binary {
        get_escape_chars(args.base.escape)
    } else {
        Vec::new()
    };
    let files = args.files.clone();

    if let Err(err) = recv_files(&mut transfer, &mut args, escape_chars, &files) {
        transfer.server_error(&err);
    }
    0
}

fn recv_files(
    transfer: &mut Transfer,
    args: &mut TrzArgs,
    escape_chars: Vec<[u8; 2]>,
    client_files: &[String],
) -> Result<(), TrzszError> {
    let action = transfer.recv_action()?;
    if !action.confirm {
        transfer.server_exit("Cancelled");
        return Ok(());
    }
    if args.base.binary && !action.support_binary {
        args.base.binary = false;
    }
    if args.base.fork && !action.support_fork {
        return Err(TrzszError::simple(
            "The client doesn't support fork to background",
        ));
    }
    if args.base.directory && !action.support_directory {
        return Err(TrzszError::simple(
            "The client doesn't support transfer directory",
        ));
    }

    let options = send_config_options(
        &args.base,
        args.base.binary,
        if args.base.binary {
            escape_chars
        } else {
            Vec::new()
        },
        client_files.to_vec(),
    );
    transfer.send_config(&action, &options)?;

    let path = std::path::absolute(&args.path).unwrap_or_else(|_| args.path.clone().into());
    let local_names = transfer.recv_files(&path)?;
    transfer.recv_exit()?;
    transfer.server_exit(&format_saved_files(&local_names, &args.path));
    Ok(())
}

/// Port of Go `TszMain`.
pub fn tsz_main(mut args: TszArgs) -> i32 {
    let _guard = ExitGuard;
    args.base.normalize();
    install_console();
    // See `trz_main`: the terminal guard must exist before any early return.
    let _guard = TerminalGuard::new();

    if args.base.fork {
        match crate::fork::fork_to_background() {
            Ok(true) => return 0,
            Ok(false) => {}
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        }
    }

    let files = match check_paths_readable(&args.files, args.base.directory) {
        Ok(files) => files,
        Err(e) => {
            eprintln!("{e}");
            return -1;
        }
    };
    if args.base.overwrite
        && let Err(e) = check_duplicate_names(&files)
    {
        eprintln!("{e}");
        return -2;
    }

    if args.base.binary && cfg!(windows) {
        println!("Binary download on Windows is not supported, auto switch to base64 mode.");
        args.base.binary = false;
    }

    let id = unique_id(cfg!(windows));
    let tunnel = tunnel_listener();
    // See `trz_main`: raw mode before the trigger, so no echo leaks back in.
    print_trigger("S", id, tunnel.as_ref().map(|(_, port)| *port).unwrap_or(0));

    let mut transfer = Transfer::new(Box::new(std::io::stdout()));
    if _guard.enabled() {
        transfer.set_term_restore(|| {
            let _ = crossterm::terminal::disable_raw_mode();
            TerminalGuard::mark_restored();
        });
    }
    spawn_input_pump(&transfer);
    handle_server_signal(&transfer);
    if let Some((listener, port)) = tunnel {
        transfer.accept_on_tunnel(listener, &format!("{id:013}"), port);
    }

    if let Err(err) = send_files(&mut transfer, &mut args, files) {
        transfer.server_error(&err);
    }
    0
}

fn send_files(
    transfer: &mut Transfer,
    args: &mut TszArgs,
    mut files: Vec<crate::proto::source_file::SourceFile>,
) -> Result<(), TrzszError> {
    let action = transfer.recv_action()?;
    if !action.confirm {
        transfer.server_exit("Cancelled");
        return Ok(());
    }
    if args.base.binary && !action.support_binary {
        args.base.binary = false;
    }
    if args.base.fork && !action.support_fork {
        return Err(TrzszError::simple(
            "The client doesn't support fork to background",
        ));
    }
    if args.base.directory && !action.support_directory {
        return Err(TrzszError::simple(
            "The client doesn't support transfer directory",
        ));
    }

    let options = send_config_options(&args.base, args.base.binary, Vec::new(), Vec::new());
    transfer.send_config(&action, &options)?;
    transfer.send_files(&mut files)?;
    let msg = transfer.recv_exit()?;
    transfer.server_exit(&msg);
    Ok(())
}

#[cfg(test)]
mod terminal_handback_tests {
    use super::{TERM_HANDBACK, handback_payload};

    /// A failed transfer must still hand the terminal back.
    #[test]
    fn the_guard_restores_everything_it_touched() {
        let payload = handback_payload(false);
        assert_eq!(payload, TERM_HANDBACK);
        for needed in [
            b"\x1b[0m".as_slice(), // attributes
            b"\x1b[?7h",           // autowrap on
            b"\x1b[?25h",          // cursor visible
            b"\x1b[u",             // saved cursor (from the trigger's \x1b[s)
            b"\x1b[?67l",          // DECBKM: Backspace sends 0x7f
            b"\x1b[<1u",           // pop the kitty keyboard protocol flags
            b"\x1b[=0;1u",         // and clear them, so Ctrl/Alt stay legacy
        ] {
            assert!(
                payload.windows(needed.len()).any(|w| w == needed),
                "missing {:?}",
                String::from_utf8_lossy(needed)
            );
        }
    }

    /// When `resetTerm` printed its own restore we must not move the cursor
    /// back to the trigger line.
    #[test]
    fn nothing_is_sent_twice() {
        assert!(handback_payload(true).is_empty());
    }

    /// Windows enters the alternate screen in `setup_console_output`; a pane on
    /// Unix must never be told to leave it.
    #[test]
    fn the_alternate_screen_is_left_only_on_windows() {
        let payload = handback_payload(false);
        let leaves_alt_screen = payload.windows(8).any(|w| w == b"\x1b[?1049l");
        assert_eq!(
            leaves_alt_screen,
            cfg!(windows),
            "payload was {:?}",
            String::from_utf8_lossy(payload)
        );
    }
}
