//! Directory (archive) interoperability with a real `trz` / `tsz` server
//! process; no external implementation needed.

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
        "trzsz-rs-dir-{tag}-{}-{}",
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

fn make_tree(root: &Path) -> PathBuf {
    let dir = root.join("tree");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    std::fs::write(dir.join("a.txt"), b"hello from a\n").unwrap();
    let blob: Vec<u8> = (0u8..=255).cycle().take(70_000).collect();
    std::fs::write(dir.join("sub/b.bin"), &blob).unwrap();
    dir
}

fn assert_tree(root: &Path) {
    let dir = root.join("tree");
    assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"hello from a\n");
    let expected: Vec<u8> = (0u8..=255).cycle().take(70_000).collect();
    assert_eq!(std::fs::read(dir.join("sub/b.bin")).unwrap(), expected);
    assert!(dir.join("empty").is_dir(), "empty directory lost");
}

/// Our client uploads a directory to the Rust `trz` server.
#[test]
fn rust_client_uploads_directory_to_trz_server() {
    let Some(trz) = server_bin("trz") else {
        eprintln!("skipped: the server binary is missing");
        return;
    };

    let src_root = temp_dir("up-src");
    let dst_root = temp_dir("up-dst");
    let tree = make_tree(&src_root);
    let mut files = check_paths_readable(&[tree.to_string_lossy().into_owned()], true).unwrap();

    let (mut client, server) = connect(&trz, &[], &dst_root);
    handshake(&mut client);
    let names = client.send_files(&mut files).unwrap();
    client.client_exit(&format_saved_files(&names, "")).unwrap();
    assert_eq!(names, vec!["tree".to_string()]);
    assert_eq!(server.wait(), 0);

    assert_tree(&dst_root);
    let _ = std::fs::remove_dir_all(&src_root);
    let _ = std::fs::remove_dir_all(&dst_root);
}

/// The Rust `tsz -d` server sends a directory to our client.
#[test]
fn rust_client_downloads_directory_from_tsz_server() {
    let Some(tsz) = server_bin("tsz") else {
        eprintln!("skipped: the server binary is missing");
        return;
    };

    let src_root = temp_dir("down-src");
    let dst_root = temp_dir("down-dst");
    let tree = make_tree(&src_root);

    let (mut client, server) = connect(
        &tsz,
        &["-d", tree.to_string_lossy().into_owned().as_str()],
        &dst_root,
    );
    handshake(&mut client);
    let names = client.recv_files(&dst_root).unwrap();
    client.client_exit(&format_saved_files(&names, "")).unwrap();
    assert_eq!(names, vec!["tree".to_string()]);
    assert_eq!(server.wait(), 0);

    assert_tree(&dst_root);
    let _ = std::fs::remove_dir_all(&src_root);
    let _ = std::fs::remove_dir_all(&dst_root);
}
