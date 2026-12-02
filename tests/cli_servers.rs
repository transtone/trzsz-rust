//! Spawn our own `trz` / `tsz` binaries as the server and drive them from a
//! scripted client, the same way `interop_files.rs` does per file kind.
//!
//! This covers the CLI wiring (trigger line, argument parsing, exit codes,
//! Windows framing) that the in-process tests skip.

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

fn connect(exe: &str, args: &[String], cwd: &Path) -> (Transfer, Server) {
    let mut child = Command::new(exe)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {exe}: {e}"));

    let stdin = child.stdin.take().expect("child stdin");
    let mut stdout = child.stdout.take().expect("child stdout");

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
            .expect("wait for the binary")
            .code()
            .unwrap_or(-1)
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "trzsz-rs-cli-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn handshake(client: &mut Transfer) {
    client
        .send_action(
            true,
            Some(&TrzszVersion::parse("1.2.0").unwrap()),
            cfg!(windows),
        )
        .unwrap();
    let cfg = client.recv_config().unwrap();
    assert_eq!(cfg.protocol, 4);
}

#[test]
fn rust_trz_server_receives() {
    let dst_dir = temp_dir("recv");
    let src_dir = temp_dir("send");
    let payload: Vec<u8> = (0u8..=255).cycle().take(150_000).collect();
    let src_path = src_dir.join("to-rust-trz.bin");
    std::fs::write(&src_path, &payload).unwrap();
    let mut files =
        check_paths_readable(&[src_path.to_string_lossy().into_owned()], false).unwrap();

    let (mut client, server) = connect(env!("CARGO_BIN_EXE_trz"), &[], &dst_dir);
    handshake(&mut client);
    let names = client.send_files(&mut files).unwrap();
    assert_eq!(names, vec!["to-rust-trz.bin".to_string()]);
    client.client_exit(&format_saved_files(&names, "")).unwrap();
    assert_eq!(server.wait(), 0);

    let saved = std::fs::read(dst_dir.join("to-rust-trz.bin")).expect("file received");
    assert_eq!(saved, payload);
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}

#[test]
fn rust_tsz_server_sends() {
    let src_dir = temp_dir("send");
    let dst_dir = temp_dir("recv");
    let payload: Vec<u8> = (0u8..=255).cycle().take(150_000).collect();
    let src_path = src_dir.join("from-rust-tsz.bin");
    std::fs::write(&src_path, &payload).unwrap();

    let (mut client, server) = connect(
        env!("CARGO_BIN_EXE_tsz"),
        &[src_path.to_string_lossy().into_owned()],
        &dst_dir,
    );
    handshake(&mut client);
    let names = client.recv_files(&dst_dir).unwrap();
    assert_eq!(names, vec!["from-rust-tsz.bin".to_string()]);
    client.client_exit(&format_saved_files(&names, "")).unwrap();
    assert_eq!(server.wait(), 0);

    let saved = std::fs::read(dst_dir.join("from-rust-tsz.bin")).expect("file received");
    assert_eq!(saved, payload);
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}

#[test]
fn rust_trz_reports_missing_source() {
    // `tsz` validates the paths before touching the protocol.
    let output = Command::new(env!("CARGO_BIN_EXE_tsz"))
        .arg("/definitely/not/here.bin")
        .output()
        .expect("run tsz");
    assert_eq!(output.status.code(), Some(1), "negative codes become 1");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("No such file"), "stderr was {stderr}");
}
