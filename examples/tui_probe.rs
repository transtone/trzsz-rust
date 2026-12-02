//! Probe: drive a TUI app in a real ConPTY and capture what it writes.
//!
//! Keys are sent one at a time with a pause; `\x1b` is Esc, `\r` is Enter and
//! `sleep<ms>` waits. Handy for checking redraw output without a terminal.
//!
//! Usage: cargo run --example tui_probe -- <exe> [keys...]

#[cfg(not(windows))]
fn main() {
    println!("windows only");
}

#[cfg(windows)]
fn main() {
    use std::io::{Read, Write};
    use std::time::{Duration, Instant};

    use conpty::ProcessOptions;

    let mut args = std::env::args().skip(1);
    let exe = args.next().expect("path to the executable");
    let keys: Vec<String> = args
        .map(|key| key.replace("\\x1b", "\u{1b}").replace("\\r", "\r"))
        .collect();

    let command = std::process::Command::new(&exe);
    let mut options = ProcessOptions::default();
    options.set_console_size(Some((110, 40)));
    let mut process = options.spawn(command).expect("spawn in conpty");

    let mut reader = process.output().expect("pty reader");
    let mut writer = process.input().expect("pty writer");

    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let sink = std::sync::Arc::clone(&seen);
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            if let Ok(mut out) = sink.lock() {
                out.extend_from_slice(&buf[..n]);
            }
        }
    });

    std::thread::sleep(Duration::from_secs(2));
    for key in &keys {
        if let Some(millis) = key.strip_prefix("sleep") {
            std::thread::sleep(Duration::from_millis(millis.parse().unwrap_or(500)));
            continue;
        }
        writer.write_all(key.as_bytes()).ok();
        writer.flush().ok();
        std::thread::sleep(Duration::from_millis(700));
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut exited = false;
    while Instant::now() < deadline {
        if !process.is_alive() {
            exited = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if !exited {
        println!("STILL RUNNING, killing");
        let _ = process.exit(1);
    }

    let raw = seen.lock().unwrap().clone();
    let text = String::from_utf8_lossy(&raw);
    // Write the capture out so it can be inspected with normal tools.
    let path = std::env::temp_dir().join("tui_probe_capture.txt");
    std::fs::write(&path, &raw).ok();
    println!("captured {} bytes to {}", raw.len(), path.display());
    for needle in ["\\x1b[2A", "\\x1b[3A", "\\x1b[4A", "\\x1b[5A"] {
        let escaped = needle.replace("\\x1b", "\u{1b}");
        if text.contains(&escaped) {
            println!("saw {needle}");
        }
    }
}
