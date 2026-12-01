//! The server's stdout *is* the protocol stream, so it must never draw a
//! progress bar there.
//!
//! Go only creates a progress bar on the client (`filter.clientOut`); our port
//! used to install one on `trz` / `tsz` too, and its `\x1b[?25l` / `\r…` output
//! got glued to the next `#SUCC:` line. A real client then dies with
//! `[TrzszError] [?25l#SUCC: …` (seen with trzsz-go v1.1.8 through tssh).
//!
//! A payload large enough to trigger several progress updates is what exposes
//! it, so this drives the real `trz` binary with ~900 KB.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;

use crossbeam_channel::Sender;

use trzsz::TrzszVersion;
use trzsz::proto::source_file::{check_paths_readable, format_saved_files};
use trzsz::proto::transfer::{Transfer, set_affected_by_windows};

/// Writer that feeds the server process and records every byte we sent.
struct Recorder {
    child_in: std::process::ChildStdin,
    sent: Vec<u8>,
}

impl Write for Recorder {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.sent.extend_from_slice(buf);
        self.child_in.write_all(buf)?;
        self.child_in.flush()?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.child_in.flush()
    }
}

struct Server {
    child: Child,
    _reader: thread::JoinHandle<()>,
}

fn connect(exe: &str, cwd: &Path) -> (Transfer, Server) {
    let mut child = Command::new(exe)
        .current_dir(cwd)
        // The field setup this guards: a non-Windows server (plain `\n` lines,
        // binary allowed) talking to a client that also treats it as non-Windows.
        .env("TRZSZ_AFFECTED_BY_WINDOWS", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {exe}: {e}"));

    let stdin = child.stdin.take().expect("child stdin");
    let mut stdout = child.stdout.take().expect("child stdout");
    set_affected_by_windows(false);

    let transfer = Transfer::new(Box::new(Recorder {
        child_in: stdin,
        sent: Vec::new(),
    }));
    let sender: Sender<Vec<u8>> = transfer.buffer_sender();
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
            .expect("wait for server")
            .code()
            .unwrap_or(-1)
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "trzsz-rs-stream-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn incompressible(len: usize) -> Vec<u8> {
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state & 0xff) as u8
        })
        .collect()
}

#[test]
fn server_stdout_has_no_progress_bar_junk() {
    let payload = incompressible(900_000);
    let src_dir = temp_dir("send");
    let dst_dir = temp_dir("recv");
    let src_path = src_dir.join("big-upload.bin");
    std::fs::write(&src_path, &payload).unwrap();
    let mut files =
        check_paths_readable(&[src_path.to_string_lossy().into_owned()], false).unwrap();

    let (mut client, server) = connect(env!("CARGO_BIN_EXE_trz"), &dst_dir);
    client
        .send_action(true, Some(&TrzszVersion::parse("1.2.0").unwrap()), false)
        .expect("send ACT");
    client.recv_config().expect("recv CFG");
    let names = client
        .send_files(&mut files)
        .expect("protocol stream must be clean");
    client.client_exit(&format_saved_files(&names, "")).unwrap();
    assert_eq!(server.wait(), 0);

    let saved = std::fs::read(dst_dir.join("big-upload.bin")).expect("file received");
    assert!(saved == payload, "content mismatch");
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}
