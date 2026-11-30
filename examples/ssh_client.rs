//! Embedding `TrzszFilter` in your own client — the Rust counterpart of
//! `examples/ssh_client.go`.
//!
//! Go talks SSH through `golang.org/x/crypto/ssh`; here the transport is the
//! system `ssh` client running inside a pty, which keeps the example free of an
//! ssh crate dependency. The filter wiring is identical:
//!
//! ```text
//!   stdin  ──┐                        ┌── server in  (ssh pty)
//!            ├── TrzszFilter ────────┤
//!   stdout ◄─┘                        ◄── server out (ssh pty)
//! ```
//!
//! Usage: `cargo run --example ssh_client -- <ssh alias or host>`

use std::io::{IsTerminal, Write};

use trzsz::config::read_trzsz_config;
use trzsz::filter::{FilterOptions, TrzszFilter};
use trzsz::pty::PtySession;

fn main() -> std::io::Result<()> {
    let target = match std::env::args().nth(1) {
        Some(target) => target,
        None => {
            eprintln!("usage: ssh_client <ssh alias or host>");
            return Ok(());
        }
    };

    let has_terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let (cols, rows) = if has_terminal {
        crossterm::terminal::size().unwrap_or((80, 24))
    } else {
        (80, 24)
    };

    let mut pty = PtySession::spawn("ssh", &["-tt".to_string(), target], cols, rows)
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let writer = pty
        .take_writer()
        .ok_or_else(|| std::io::Error::other("no pty writer"))?;
    let reader = pty
        .take_reader()
        .ok_or_else(|| std::io::Error::other("no pty reader"))?;

    let raw = has_terminal && crossterm::terminal::enable_raw_mode().is_ok();

    // Go `filter.readTrzszConfig()`: `~/.trzsz.conf` supplies default paths and
    // progress colours.
    let (config, warnings) = read_trzsz_config();
    for warning in &warnings {
        eprintln!("Warning: {warning}");
    }

    let mut filter = TrzszFilter::new(
        Box::new(std::io::stdin()),
        Box::new(std::io::stdout()),
        Box::new(writer),
        Box::new(reader),
        FilterOptions {
            terminal_columns: cols,
            enable_osc52: true,
            ..FilterOptions::default()
        },
    )
    .with_config(config);

    // A resize poller, like the CLI: `crossterm::terminal::size` on a timer.
    let control = pty.control();
    let resize_control = std::sync::Arc::clone(&control);
    std::thread::spawn(move || {
        let mut last = crossterm::terminal::size().ok();
        loop {
            std::thread::sleep(std::time::Duration::from_millis(200));
            let size = crossterm::terminal::size().ok();
            if size.is_some() && size != last {
                last = size;
                if let Some((cols, rows)) = size {
                    trzsz::pty::resize(&resize_control, cols, rows);
                }
            }
        }
    });

    // Wait for the child, then release the pty so the pump sees EOF.
    let exit_watcher = std::thread::spawn(move || {
        let code = control.wait();
        control.close();
        code
    });

    let result = filter.run();
    if raw {
        let _ = crossterm::terminal::disable_raw_mode();
    }
    let code = exit_watcher.join().unwrap_or(-1);

    if let Err(e) = result {
        let mut out = std::io::stdout();
        let _ = out.write_all(format!("\r\ntrzsz: {e}\r\n").as_bytes());
        let _ = out.flush();
    }
    std::process::exit(code);
}
