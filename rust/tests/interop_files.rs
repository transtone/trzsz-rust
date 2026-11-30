//! Interoperability of the CLI with an in-process client: a real `trz` / `tsz`
//! process is the server, the Rust side plays the client (the `trzsz` filter),
//! which is exactly how the pieces meet in the real world.
//!
//! No external implementation is needed; the binaries are the ones cargo just
//! built for this test run.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;

use trzsz::TrzszVersion;
use trzsz::proto::source_file::{check_paths_readable, format_saved_files};
use trzsz::proto::transfer::{Transfer, set_affected_by_windows};

struct Server {
    child: Child,
    _reader: thread::JoinHandle<()>,
}

/// Spawn a server binary and wire its stdio to a `Transfer` acting as the client.
fn connect(command: &str, args: &[&str], cwd: &Path) -> (Transfer, Server) {
    let mut child = Command::new(command)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {command}: {e}"));

    let stdin = child.stdin.take().expect("child stdin");
    let mut stdout = child.stdout.take().expect("child stdout");

    // Windows uses the `"!\n"` newline and disables binary mode.
    set_affected_by_windows(cfg!(windows));

    let transfer = Transfer::new(Box::new(stdin));
    let sender = transfer.buffer_sender();
    let reader = thread::spawn(move || {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if sender.send(buf[..n].to_vec()).is_err() {
                        return;
                    }
                }
            }
        }
    });

    (
        transfer,
        Server {
            child,
            _reader: reader,
        },
    )
}

impl Server {
    fn wait(mut self) -> i32 {
        self.child
            .wait()
            .expect("wait for the server binary")
            .code()
            .unwrap_or(-1)
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "trzsz-rs-interop-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The server side of these tests is our own `trz` / `tsz` binary, so the
/// suite needs no external implementation.
fn server_bin(which: &str) -> Option<String> {
    let path = if which == "trz" {
        env!("CARGO_BIN_EXE_trz")
    } else {
        env!("CARGO_BIN_EXE_tsz")
    };
    Path::new(path).exists().then(|| path.to_string())
}

/// Upload: the Rust client sends a file to the Rust `trz` server.
#[test]
fn rust_client_uploads_to_trz_server() {
    let Some(trz) = server_bin("trz") else {
        eprintln!("skipped: the server binary is missing");
        return;
    };

    let src_dir = temp_dir("up-src");
    let dst_dir = temp_dir("up-dst");
    let payload: Vec<u8> = (0u8..=255).cycle().take(200_000).collect();
    let src_path = src_dir.join("upload.bin");
    std::fs::write(&src_path, &payload).unwrap();
    let mut files =
        check_paths_readable(&[src_path.to_string_lossy().into_owned()], false).unwrap();

    let (mut client, server) = connect(&trz, &[], &dst_dir);
    client
        .send_action(
            true,
            Some(&TrzszVersion::parse("1.2.0").unwrap()),
            cfg!(windows),
        )
        .unwrap();
    let _cfg = client.recv_config().unwrap();
    let names = client.send_files(&mut files).unwrap();
    client.client_exit(&format_saved_files(&names, "")).unwrap();
    assert_eq!(names, vec!["upload.bin".to_string()]);
    assert_eq!(server.wait(), 0);

    let saved = std::fs::read(dst_dir.join("upload.bin")).expect("the server saved the file");
    assert_eq!(saved, payload);
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}

/// Download: the Rust `tsz` server sends a file to the Rust client.
#[test]
fn rust_client_downloads_from_tsz_server() {
    let Some(tsz) = server_bin("tsz") else {
        eprintln!("skipped: the server binary is missing");
        return;
    };

    let src_dir = temp_dir("down-src");
    let dst_dir = temp_dir("down-dst");
    let payload: Vec<u8> = (0u8..=255).cycle().take(200_000).collect();
    let src_path = src_dir.join("download.bin");
    std::fs::write(&src_path, &payload).unwrap();

    let (mut client, server) = connect(
        &tsz,
        &[src_path.to_string_lossy().into_owned().as_str()],
        &dst_dir,
    );
    client
        .send_action(
            true,
            Some(&TrzszVersion::parse("1.2.0").unwrap()),
            cfg!(windows),
        )
        .unwrap();
    let cfg = client.recv_config().unwrap();
    assert_eq!(cfg.protocol, 4);
    let names = client.recv_files(&dst_dir).unwrap();
    client.client_exit(&format_saved_files(&names, "")).unwrap();
    assert_eq!(names, vec!["download.bin".to_string()]);
    assert_eq!(server.wait(), 0);

    let saved =
        std::fs::read(dst_dir.join("download.bin")).expect("the Rust client saved the file");
    assert_eq!(saved, payload);
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}

/// The streaming sender must stay wire compatible with Go: send a multi-megabyte
/// incompressible file (so the profitability probe picks "no compression").
#[test]
fn rust_client_uploads_large_incompressible_to_trz_server() {
    let Some(trz) = server_bin("trz") else {
        eprintln!("skipped: the server binary is missing");
        return;
    };

    let src_dir = temp_dir("big-src");
    let dst_dir = temp_dir("big-dst");
    let mut state: u64 = 0x243F_6A88_85A3_08D3;
    let payload: Vec<u8> = (0..2_000_003)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state & 0xff) as u8
        })
        .collect();
    let src_path = src_dir.join("big.bin");
    std::fs::write(&src_path, &payload).unwrap();
    let mut files =
        check_paths_readable(&[src_path.to_string_lossy().into_owned()], false).unwrap();

    let (mut client, server) = connect(&trz, &[], &dst_dir);
    client
        .send_action(
            true,
            Some(&TrzszVersion::parse("1.2.0").unwrap()),
            cfg!(windows),
        )
        .unwrap();
    client.recv_config().unwrap();
    let names = client.send_files(&mut files).unwrap();
    client.client_exit(&format_saved_files(&names, "")).unwrap();
    assert_eq!(server.wait(), 0);

    let saved = std::fs::read(dst_dir.join("big.bin")).expect("the server saved the file");
    assert_eq!(saved.len(), payload.len());
    assert!(saved == payload, "content mismatch after streaming upload");
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}
