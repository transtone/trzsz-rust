//! WP2: pause / resume mid transfer, and the Ctrl-C prompt that drives it.
//!
//! The pause handle is the same one the wrapper's input pump uses, so these
//! tests exercise the real cross-thread path rather than a test-only hook.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crossbeam_channel::Sender;

use trzsz::proto::source_file::{check_paths_readable, format_saved_files};
use trzsz::proto::transfer::{SendConfigOptions, Transfer, set_affected_by_windows};
use trzsz::{TrzszBuffer, TrzszVersion};

struct ChanWriter(Sender<Vec<u8>>);

impl Write for ChanWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .send(buf.to_vec())
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn connected_pair() -> (Transfer, Transfer) {
    set_affected_by_windows(false);
    let server_buffer = TrzszBuffer::new();
    let client_buffer = TrzszBuffer::new();
    let to_server = server_buffer.sender();
    let to_client = client_buffer.sender();
    let server = Transfer::new_with_buffer(server_buffer, Box::new(ChanWriter(to_client)));
    let client = Transfer::new_with_buffer(client_buffer, Box::new(ChanWriter(to_server)));
    (server, client)
}

fn options() -> SendConfigOptions {
    SendConfigOptions {
        quiet: true,
        binary: false,
        directory: false,
        overwrite: true,
        fork: false,
        bufsize: 1024 * 1024,
        timeout: 20,
        compress: 2,
        escape_chars: Vec::new(),
        client_files: Vec::new(),
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "trzsz-rs-pause-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_source(dir: &Path, name: &str, content: &[u8]) -> String {
    let path = dir.join(name);
    std::fs::write(&path, content).unwrap();
    path.to_string_lossy().into_owned()
}

/// Incompressible payload so the transfer spans many chunks.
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
fn pause_then_resume_still_completes() {
    let payload = incompressible(400_000);
    let src_dir = temp_dir("src");
    let dst_dir = temp_dir("dst");
    let src_path = write_source(&src_dir, "paused.bin", &payload);
    let mut files = check_paths_readable(std::slice::from_ref(&src_path), false).unwrap();

    let (mut server, mut client) = connected_pair();
    let pause: Arc<trzsz::proto::TransferControl> = client.control();
    let pauser = thread::spawn({
        let pause = Arc::clone(&pause);
        move || {
            thread::sleep(Duration::from_millis(5));
            pause.pause();
            thread::sleep(Duration::from_millis(150));
            assert!(pause.is_pausing());
            pause.resume();
        }
    });

    let client_thread = thread::spawn(move || {
        client
            .send_action(true, Some(&TrzszVersion::parse("1.2.0").unwrap()), false)
            .unwrap();
        client.recv_config().unwrap();
        let names = client.send_files(&mut files).unwrap();
        client.client_exit(&format_saved_files(&names, "")).unwrap();
        names
    });

    let act = server.recv_action().unwrap();
    server.send_config(&act, &options()).unwrap();
    let names = server.recv_files(&dst_dir).unwrap();
    let _ = server.recv_exit().unwrap();

    assert_eq!(names, vec!["paused.bin".to_string()]);
    assert_eq!(client_thread.join().unwrap(), names);
    pauser.join().unwrap();
    assert_eq!(std::fs::read(dst_dir.join("paused.bin")).unwrap(), payload);
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}
