//! Resume (prefix hash) interoperability against a real `trz` / `tsz` server
//! process.
//!
//! Same setup as `interop_files.rs`: the Rust side is the client, our own server
//! binary answers, so no external implementation is needed.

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
        "trzsz-rs-resume-{tag}-{}-{}",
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

fn handshake(client: &mut Transfer) {
    client
        .send_action(
            true,
            Some(&TrzszVersion::parse("1.2.0").unwrap()),
            cfg!(windows),
        )
        .unwrap();
    client.recv_config().unwrap();
}

/// 12 MiB source, destination keeps the first 10 MiB (one hash step) plus junk.
fn resume_fixture(name: &str) -> (Vec<u8>, Vec<u8>) {
    let payload: Vec<u8> = (0u8..=255).cycle().take(12 * 1024 * 1024).collect();
    let mut partial = payload[..10 * 1024 * 1024].to_vec();
    partial.extend(std::iter::repeat_n(0x5Au8, 1024 * 1024));
    let _ = name;
    (payload, partial)
}

/// Our sender resumes against the Rust `trz` receiver (`trz -y`).
#[test]
fn rust_client_resumes_to_trz_server() {
    let Some(trz) = server_bin("trz") else {
        eprintln!("skipped: the server binary is missing");
        return;
    };

    let (payload, partial) = resume_fixture("up");
    let src_dir = temp_dir("up-src");
    let dst_dir = temp_dir("up-dst");
    let src_path = src_dir.join("resume-up.bin");
    std::fs::write(&src_path, &payload).unwrap();
    std::fs::write(dst_dir.join("resume-up.bin"), &partial).unwrap();
    let mut files =
        check_paths_readable(&[src_path.to_string_lossy().into_owned()], false).unwrap();

    let (mut client, server) = connect(&trz, &["-y"], &dst_dir);
    handshake(&mut client);
    let names = client.send_files(&mut files).unwrap();
    client.client_exit(&format_saved_files(&names, "")).unwrap();
    assert_eq!(names, vec!["resume-up.bin".to_string()]);
    assert_eq!(server.wait(), 0);

    let saved = std::fs::read(dst_dir.join("resume-up.bin")).expect("the server saved the file");
    assert_eq!(saved, payload, "resumed file must match the source");
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}

/// Our receiver resumes against the Rust `tsz` sender (`tsz -y`).
#[test]
fn rust_client_resumes_from_tsz_server() {
    let Some(tsz) = server_bin("tsz") else {
        eprintln!("skipped: the server binary is missing");
        return;
    };

    let (payload, partial) = resume_fixture("down");
    let src_dir = temp_dir("down-src");
    let dst_dir = temp_dir("down-dst");
    let src_path = src_dir.join("resume-down.bin");
    std::fs::write(&src_path, &payload).unwrap();
    std::fs::write(dst_dir.join("resume-down.bin"), &partial).unwrap();

    let (mut client, server) = connect(
        &tsz,
        &["-y", src_path.to_string_lossy().into_owned().as_str()],
        &dst_dir,
    );
    handshake(&mut client);
    let names = client.recv_files(&dst_dir).unwrap();
    client.client_exit(&format_saved_files(&names, "")).unwrap();
    assert_eq!(names, vec!["resume-down.bin".to_string()]);
    assert_eq!(server.wait(), 0);

    let saved =
        std::fs::read(dst_dir.join("resume-down.bin")).expect("the Rust client saved the file");
    assert_eq!(saved, payload, "resumed file must match the source");
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}
