//! Wrapper client logic (`TrzszFilter` equivalent) without a pty: the "server"
//! side is another in-process `Transfer`, so the file handling can be tested on
//! machines where ConPTY/ptys are unavailable.
//!
//! The full `trzsz <cmd>` end-to-end path needs a real console; those tests live
//! in `wrapper_e2e.rs` and are `#[ignore]`d.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;

use crossbeam_channel::Sender;

use trzsz::TrzszBuffer;
use trzsz::TrzszVersion;
use trzsz::config::TrzszConfig;
use trzsz::proto::source_file::{check_paths_readable, format_saved_files};
use trzsz::proto::transfer::{SendConfigOptions, Transfer, set_affected_by_windows};
use trzsz::wrapper::{Trigger, run_client};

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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "trzsz-rs-wrapper-unit-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The wrapper reads these from the process environment, so tests that set them
/// must not run concurrently.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn options() -> SendConfigOptions {
    SendConfigOptions {
        quiet: true,
        bufsize: 1024 * 1024,
        timeout: 20,
        ..SendConfigOptions::default()
    }
}

fn trigger(mode: char) -> Trigger {
    Trigger {
        mode,
        version: TrzszVersion::parse("1.2.0").unwrap(),
        unique_id: "1680000000000".to_string(),
        port: 0,
        win_server: false,
        tmux_prefix: String::new(),
        tmux_pane_id: String::new(),
    }
}

#[test]
fn wrapper_client_downloads() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let src_dir = temp_dir("down-src");
    let dst_dir = temp_dir("down-dst");
    let payload: Vec<u8> = (0u8..=255).cycle().take(150_000).collect();
    let src_path = src_dir.join("filtered.bin");
    std::fs::write(&src_path, &payload).unwrap();
    let mut files =
        check_paths_readable(&[src_path.to_string_lossy().into_owned()], false).unwrap();

    let (mut server, mut client) = connected_pair();
    let dst_for_client = dst_dir.clone();

    let server_thread = thread::spawn(move || {
        let act = server.recv_action().unwrap();
        server.send_config(&act, &options()).unwrap();
        server.send_files(&mut files).unwrap();
        let msg = server.recv_exit().unwrap();
        assert_eq!(
            msg,
            format_saved_files(
                &["filtered.bin".to_string()],
                &dst_for_client.to_string_lossy()
            )
        );
    });

    // The wrapper picks the download directory from this env var.
    unsafe { std::env::set_var("TRZSZ_WRAPPER_DOWNLOAD_DIR", &dst_dir) };
    let message =
        run_client(&mut client, &trigger('S'), &TrzszConfig::default()).expect("client download");
    unsafe { std::env::remove_var("TRZSZ_WRAPPER_DOWNLOAD_DIR") };

    server_thread.join().unwrap();
    assert!(message.contains("Saved 1 file/directory"));
    assert_eq!(
        std::fs::read(dst_dir.join("filtered.bin")).unwrap(),
        payload
    );

    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}

#[test]
fn wrapper_client_uploads() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let src_dir = temp_dir("up-src");
    let dst_dir = temp_dir("up-dst");
    let payload: Vec<u8> = (0u8..=255).cycle().take(150_000).collect();
    let src_path = src_dir.join("filtered-up.bin");
    std::fs::write(&src_path, &payload).unwrap();

    let (mut server, mut client) = connected_pair();
    let dst_for_server = dst_dir.clone();

    let server_thread = thread::spawn(move || {
        let act = server.recv_action().unwrap();
        server.send_config(&act, &options()).unwrap();
        let names = server.recv_files(&dst_for_server).unwrap();
        server.recv_exit().unwrap();
        names
    });

    unsafe { std::env::set_var("TRZSZ_WRAPPER_UPLOAD_FILES", &src_path) };
    let message =
        run_client(&mut client, &trigger('R'), &TrzszConfig::default()).expect("client upload");
    unsafe { std::env::remove_var("TRZSZ_WRAPPER_UPLOAD_FILES") };

    let names = server_thread.join().unwrap();
    assert_eq!(names, vec!["filtered-up.bin".to_string()]);
    assert!(message.contains("Saved 1 file/directory"));
    assert_eq!(
        std::fs::read(dst_dir.join("filtered-up.bin")).unwrap(),
        payload
    );

    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}

#[test]
fn wrapper_client_without_files_is_rejected() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (mut server, mut client) = connected_pair();
    let server_thread = thread::spawn(move || {
        let act = server.recv_action().unwrap();
        assert!(!act.confirm, "a cancellation must be advertised");
    });

    unsafe { std::env::remove_var("TRZSZ_WRAPPER_UPLOAD_FILES") };
    let result = run_client(&mut client, &trigger('R'), &TrzszConfig::default());
    server_thread.join().unwrap();
    assert!(result.is_err(), "upload without files must fail");
    let _ = Path::new(".");
}
