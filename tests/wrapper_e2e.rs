//! End-to-end test of the `trzsz` wrapper: it runs a real `tsz` / `trz` inside a
//! pty, detects the trigger line and plays the client side itself.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "trzsz-rs-wrapper-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run the wrapper and return its exit code plus everything it printed.
fn run_wrapper(args: &[&str], cwd: &std::path::Path, env: &[(&str, String)]) -> (i32, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_trzsz"));
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .envs(env.iter().map(|(k, v)| (*k, v.clone())));

    let mut child = command.spawn().expect("spawn trzsz wrapper");
    let mut stdin = child.stdin.take().expect("wrapper stdin");

    let mut stdout = child.stdout.take().expect("wrapper stdout");
    let mut stderr = child.stderr.take().expect("wrapper stderr");

    // The wrapper runs a ConPTY, which asks the terminal for the cursor
    // position; a real terminal answers, so this headless harness has to.
    let out_reader = thread::spawn(move || {
        let mut text = String::new();
        let mut buf = [0u8; 4096];
        let mut answered = 0usize;
        loop {
            match stdout.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    text.push_str(&String::from_utf8_lossy(&buf[..n]));
                    let queries = text.matches("\u{1b}[6n").count();
                    while answered < queries {
                        let _ = stdin.write_all("\u{1b}[1;1R".as_bytes());
                        let _ = stdin.flush();
                        answered += 1;
                    }
                }
            }
        }
        text
    });
    let err_reader = thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });

    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let stdout = out_reader.join().unwrap_or_default();
            let stderr = err_reader.join().unwrap_or_default();
            panic!("the wrapper did not finish in time; stdout=[{stdout}] stderr=[{stderr}]");
        }
        thread::sleep(Duration::from_millis(50));
    };

    let stdout = out_reader.join().unwrap();
    let stderr = err_reader.join().unwrap();
    (
        status.code().unwrap_or(-1),
        format!("{stdout}\n--- stderr ---\n{stderr}"),
    )
}

// Requires a real console: ConPTY asks the terminal for the cursor position and
// stalls when nobody answers, which a piped test harness cannot provide.
#[ignore = "needs a real terminal (ConPTY cursor query)"]
#[test]
fn wrapper_downloads_from_tsz_over_a_pty() {
    let src_dir = temp_dir("down-src");
    let dst_dir = temp_dir("down-dst");
    let payload: Vec<u8> = (0u8..=255).cycle().take(120_000).collect();
    let src_path = src_dir.join("wrapped.bin");
    std::fs::write(&src_path, &payload).unwrap();

    let (code, output) = run_wrapper(
        &[env!("CARGO_BIN_EXE_tsz"), &src_path.to_string_lossy()],
        &dst_dir,
        &[(
            "TRZSZ_WRAPPER_DOWNLOAD_DIR",
            dst_dir.to_string_lossy().into_owned(),
        )],
    );
    assert_eq!(code, 0, "wrapper failed:\n{output}");

    let saved = std::fs::read(dst_dir.join("wrapped.bin"))
        .unwrap_or_else(|e| panic!("file not downloaded ({e}):\n{output}"));
    assert_eq!(saved, payload, "downloaded content mismatch:\n{output}");

    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}

#[ignore = "needs a real terminal (ConPTY cursor query)"]
#[test]
fn wrapper_uploads_to_trz_over_a_pty() {
    let src_dir = temp_dir("up-src");
    let dst_dir = temp_dir("up-dst");
    let payload: Vec<u8> = (0u8..=255).cycle().take(90_000).collect();
    let src_path = src_dir.join("pushed.bin");
    std::fs::write(&src_path, &payload).unwrap();

    let (code, output) = run_wrapper(
        &[env!("CARGO_BIN_EXE_trz")],
        &dst_dir,
        &[(
            "TRZSZ_WRAPPER_UPLOAD_FILES",
            src_path.to_string_lossy().into_owned(),
        )],
    );
    assert_eq!(code, 0, "wrapper failed:\n{output}");

    let saved = std::fs::read(dst_dir.join("pushed.bin"))
        .unwrap_or_else(|e| panic!("file not uploaded ({e}):\n{output}"));
    assert_eq!(saved, payload, "uploaded content mismatch:\n{output}");

    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}

#[test]
fn wrapper_parses_the_trigger_line() {
    use trzsz::wrapper::parse_trigger;

    let line = b"\x1b[s::TRZSZ:TRANSFER:S:1.2.0:1680000000000:43165\r\n";
    let trigger = parse_trigger(line).expect("trigger must be detected");
    assert_eq!(trigger.mode, 'S');
    assert_eq!(trigger.version.to_string(), "1.2.0");
    assert_eq!(trigger.unique_id, "1680000000000");
    assert_eq!(trigger.port, 43165);
    assert!(!trigger.win_server);

    // Go marks a Windows server by a 13 digit id ending in "10".
    let windows = b"::TRZSZ:TRANSFER:R:1.2.0:1680000000010:1\r\n";
    assert!(parse_trigger(windows).expect("trigger").win_server);

    assert!(parse_trigger(b"no trigger here").is_none());
}
