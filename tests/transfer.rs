//! End-to-end protocol tests: two `Transfer`s wired into each other, the way a
//! client (Go `TrzszFilter`) talks to a server (`trz` / `tsz`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;

use crossbeam_channel::Sender;

use trzsz::proto::encoding::decode_string;
use trzsz::proto::escape::get_escape_chars;
use trzsz::proto::source_file::{check_paths_readable, format_saved_files};
use trzsz::proto::transfer::{
    PROTOCOL_VERSION3, SendConfigOptions, Transfer, TransferAction, TransferConfig,
    set_affected_by_windows,
};
use trzsz::{TrzszBuffer, TrzszVersion};

/// A `Write` that pushes whatever a transfer sends into the peer's buffer.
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

/// Wire two transfers into each other: whatever one writes lands in the
/// other's input buffer.
fn connected_pair() -> (Transfer, Transfer) {
    // Go's tests do the same: behave like on Linux regardless of the host.
    set_affected_by_windows(false);
    let server_buffer = TrzszBuffer::new();
    let client_buffer = TrzszBuffer::new();
    let to_server = server_buffer.sender();
    let to_client = client_buffer.sender();
    let server = Transfer::new_with_buffer(server_buffer, Box::new(ChanWriter(to_client)));
    let client = Transfer::new_with_buffer(client_buffer, Box::new(ChanWriter(to_server)));
    (server, client)
}

fn options(binary: bool) -> SendConfigOptions {
    SendConfigOptions {
        quiet: true,
        binary,
        bufsize: 1024 * 1024,
        timeout: 20,
        escape_chars: if binary {
            get_escape_chars(false)
        } else {
            Vec::new()
        },
        ..SendConfigOptions::default()
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "trzsz-rs-test-{tag}-{}-{}",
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

fn action(protocol: i32) -> String {
    let action = TransferAction {
        protocol,
        lang: "rs".to_string(),
        version: "1.2.0".to_string(),
        confirm: true,
        support_binary: true,
        support_directory: true,
        ..TransferAction::default()
    };
    serde_json::to_string(&action).unwrap()
}

/// Hand a raw `#TYPE:payload` line to a transfer, as if it came from the peer.
/// `payload` must already be in wire form (base64 for `ACT`).
fn feed_line(transfer: &Transfer, typ: &str, payload: &str) {
    let newline = transfer.config().newline.clone();
    let line = format!("#{typ}:{payload}{newline}");
    transfer.add_received_data(line.into_bytes());
}

/// Client sends files, server receives them (Go `TrzszFilter.downloadFiles` ⇄
/// `trz.recvFiles`).
fn run_client_to_server(binary: bool, protocol: i32, content: &[u8], name: &str) -> Vec<String> {
    let src_dir = temp_dir("src");
    let dst_dir = temp_dir("dst");
    let src_path = write_source(&src_dir, name, content);
    let mut files = check_paths_readable(std::slice::from_ref(&src_path), false).unwrap();

    let (mut server, mut client) = connected_pair();
    let expected_msg = format_saved_files(&[name.to_string()], "");

    let client_thread = thread::spawn(move || {
        if protocol >= PROTOCOL_VERSION3 {
            client
                .send_action(true, Some(&TrzszVersion::parse("1.2.0").unwrap()), false)
                .unwrap();
        } else {
            // An old client advertises its own protocol version.
            client.send_string("ACT", &action(protocol)).unwrap();
        }
        let cfg = client.recv_config().unwrap();
        assert_eq!(cfg.protocol, protocol);
        let names = client.send_files(&mut files).unwrap();
        client.client_exit(&format_saved_files(&names, "")).unwrap();
        names
    });

    let act = server.recv_action().unwrap();
    assert!(act.confirm);
    server.send_config(&act, &options(binary)).unwrap();
    let local_names = server.recv_files(&dst_dir).unwrap();
    let msg = server.recv_exit().unwrap();
    assert_eq!(msg, expected_msg);

    let remote_names = client_thread.join().unwrap();
    assert_eq!(remote_names, vec![name.to_string()]);
    let saved = std::fs::read(dst_dir.join(name)).unwrap();
    assert_eq!(saved, content);
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
    local_names
}

/// Server sends files, client receives them (Go `TrzszFilter.uploadFiles` ⇄
/// `tsz.sendFiles`).
fn run_server_to_client(binary: bool, content: &[u8], name: &str) -> Vec<String> {
    let src_dir = temp_dir("src");
    let dst_dir = temp_dir("dst");
    let src_path = write_source(&src_dir, name, content);
    let files = check_paths_readable(std::slice::from_ref(&src_path), false).unwrap();

    let (mut server, mut client) = connected_pair();
    let expected_msg = format_saved_files(&[name.to_string()], "");

    let client_thread = thread::spawn({
        let dst_dir = dst_dir.clone();
        move || {
            client
                .send_action(true, Some(&TrzszVersion::parse("1.2.0").unwrap()), false)
                .unwrap();
            let cfg = client.recv_config().unwrap();
            assert_eq!(cfg.protocol, 4);
            let names = client.recv_files(&dst_dir).unwrap();
            client.client_exit(&format_saved_files(&names, "")).unwrap();
            names
        }
    });

    let act = server.recv_action().unwrap();
    server.send_config(&act, &options(binary)).unwrap();
    let mut files = files;
    server.send_files(&mut files).unwrap();
    let msg = server.recv_exit().unwrap();
    assert_eq!(msg, expected_msg);
    let msg = client_thread.join().unwrap();

    let saved = std::fs::read(dst_dir.join(name)).unwrap();
    assert_eq!(saved, content);
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
    msg
}

#[test]
fn client_to_server_base64() {
    let names = run_client_to_server(false, 4, b"hello trzsz\n", "hello.txt");
    assert_eq!(names, vec!["hello.txt".to_string()]);
}

#[test]
fn client_to_server_binary() {
    let payload: Vec<u8> = (0u8..=255).cycle().take(300_000).collect();
    let names = run_client_to_server(true, 4, &payload, "binary.bin");
    assert_eq!(names, vec!["binary.bin".to_string()]);
}

#[test]
fn client_to_server_legacy_protocol2() {
    // protocol < 3 uses the plain file name exchange, and base64 mode then
    // means the payload is always zstd-compressed.
    let payload: Vec<u8> = (0u8..=255).cycle().take(200_000).collect();
    let names = run_client_to_server(false, 2, &payload, "legacy.bin");
    assert_eq!(names, vec!["legacy.bin".to_string()]);
}

#[test]
fn server_to_client_base64() {
    let names = run_server_to_client(false, b"download me\n", "down.txt");
    assert_eq!(names, vec!["down.txt".to_string()]);
}

#[test]
fn server_to_client_binary() {
    let payload: Vec<u8> = (0u8..=255).cycle().take(300_000).collect();
    let names = run_server_to_client(true, &payload, "down.bin");
    assert_eq!(names, vec!["down.bin".to_string()]);
}

#[test]
fn empty_file_roundtrip() {
    let names = run_client_to_server(false, 4, b"", "empty.txt");
    assert_eq!(names, vec!["empty.txt".to_string()]);
    let names = run_server_to_client(true, b"", "empty.bin");
    assert_eq!(names, vec!["empty.bin".to_string()]);
}

#[test]
fn act_line_matches_go_client() {
    // Captured from the Go client: `#ACT:` + zlib + base64.
    const ACT: &str = "eJyrVspJzEtXslJQKqhU0lFQSs7PS8ssygUKlBSVpgIFylKLijPz80AqDPUM9AxAiopLCwryi0riUzKLEAoLivJL8pPzc4AiBrUAlAQbEA==";
    let (mut server, _client) = connected_pair();
    feed_line(&server, "ACT", ACT);
    let act = server.recv_action().unwrap();
    assert_eq!(act.lang, "py");
    assert_eq!(act.version, "1.0.0");
    assert!(act.confirm);
    assert!(act.support_directory);
    assert_eq!(act.protocol, 0);
    // `newline` and `binary` are absent in that payload, so Go falls back to
    // the field defaults: "\n" and true.
    assert_eq!(act.newline, "\n");
    assert!(act.support_binary);
    assert_eq!(server.config().newline, "\n");
}

#[test]
fn send_config_wire_format() {
    let buffer = TrzszBuffer::new();
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut transfer = Transfer::new_with_buffer(buffer, Box::new(ChanWriter(tx)));
    let act: TransferAction = serde_json::from_str(&action(4)).expect("build a protocol 4 action");
    let mut opts = options(true);
    opts.overwrite = true;
    opts.compress = 1;
    opts.client_files = vec!["/tmp/a.txt".to_string()];
    transfer.send_config(&act, &opts).unwrap();

    let written: Vec<u8> = rx.try_iter().flatten().collect();
    let line = String::from_utf8_lossy(&written);
    let payload = line
        .strip_prefix("#CFG:")
        .and_then(|s| s.strip_suffix('\n'))
        .expect("a single CFG line");
    // Protocol payloads are zlib + base64 encoded.
    let cfg_str = String::from_utf8(decode_string(payload).unwrap()).unwrap();
    let cfg: serde_json::Value = serde_json::from_str(&cfg_str).unwrap();
    assert_eq!(cfg["lang"], "rs");
    assert_eq!(cfg["binary"], true);
    assert_eq!(cfg["quiet"], true);
    assert_eq!(cfg["overwrite"], true);
    assert_eq!(cfg["compress"], 1);
    assert_eq!(cfg["protocol"], 4);
    assert_eq!(cfg["bufsize"], 1024 * 1024);
    assert_eq!(cfg["client_files"][0], "/tmp/a.txt");
    // Go sends `[][]unicode`, i.e. pairs of ISO-8859-1 strings.
    assert_eq!(cfg["escape_chars"][0][0], "\u{ee}");
    assert_eq!(cfg["escape_chars"][0][1], "\u{ee}\u{ee}");
    assert_eq!(cfg["escape_chars"][1][0], "~");
    assert_eq!(cfg["escape_chars"][1][1], "\u{ee}1");
    // and the receiver re-uses the very same table
    assert!(transfer.config().binary);
    assert_eq!(
        transfer
            .config()
            .escape_table
            .as_ref()
            .map(|t| t.total_count()),
        Some(2)
    );
    assert_eq!(transfer.config().compress, 1);
    assert_eq!(
        transfer.config().client_files,
        vec!["/tmp/a.txt".to_string()]
    );
}

#[test]
fn transfer_config_defaults_match_go() {
    let cfg = TransferConfig::default();
    assert_eq!(cfg.timeout, 20);
    assert_eq!(cfg.newline, "\n");
    assert_eq!(cfg.max_buf_size, 10 * 1024 * 1024);
    assert_eq!(
        serde_json::to_value(&cfg).unwrap()["bufsize"],
        10 * 1024 * 1024
    );
}

#[test]
fn format_saved_files_matches_go() {
    assert_eq!(
        format_saved_files(&["a.txt".to_string()], "/tmp"),
        "Saved 1 file/directory to /tmp\r\n- a.txt"
    );
    assert_eq!(
        format_saved_files(&["a.txt".to_string(), "b.txt".to_string()], "."),
        "Saved 2 files/directories to .\r\n- a.txt\r\n- b.txt"
    );
    assert_eq!(format_saved_files(&[], ""), "Saved 0 file/directory");
}

/// A writer that counts the bytes it hands to the peer, to prove that a
/// resumed transfer does not resend the whole file.
struct CountingWriter {
    inner: ChanWriter,
    counter: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.counter
            .fetch_add(buf.len(), std::sync::atomic::Ordering::SeqCst);
        self.inner.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Resuming: the destination already holds a partially transferred file.
#[test]
fn resume_from_partial_file() {
    set_affected_by_windows(false);

    // 25 MiB source so that more than one 10 MiB prefix-hash step is needed.
    let payload: Vec<u8> = (0u8..=255).cycle().take(25 * 1024 * 1024).collect();
    let src_dir = temp_dir("resume-src");
    let dst_dir = temp_dir("resume-dst");
    let src_path = write_source(&src_dir, "resume.bin", &payload);
    let mut files = check_paths_readable(std::slice::from_ref(&src_path), false).unwrap();

    // The receiver keeps the first 10 MiB (a full hash step) and has garbage after.
    let mut partial = payload[..10 * 1024 * 1024].to_vec();
    partial.extend(std::iter::repeat_n(0xAAu8, 2 * 1024 * 1024));
    std::fs::write(dst_dir.join("resume.bin"), &partial).unwrap();

    let server_buffer = TrzszBuffer::new();
    let client_buffer = TrzszBuffer::new();
    let to_server = server_buffer.sender();
    let to_client = client_buffer.sender();
    let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counting = CountingWriter {
        inner: ChanWriter(to_server),
        counter: std::sync::Arc::clone(&counter),
    };
    let mut server = Transfer::new_with_buffer(server_buffer, Box::new(ChanWriter(to_client)));
    let mut client = Transfer::new_with_buffer(client_buffer, Box::new(counting));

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
    let mut opts = options(false);
    opts.overwrite = true; // keep the existing name, so the prefix hash kicks in
    server.send_config(&act, &opts).unwrap();
    let names = server.recv_files(&dst_dir).unwrap();
    server.recv_exit().unwrap();
    let remote_names = client_thread.join().unwrap();

    assert_eq!(remote_names, vec!["resume.bin".to_string()]);
    assert_eq!(names, vec!["resume.bin".to_string()]);
    let saved = std::fs::read(dst_dir.join("resume.bin")).unwrap();
    assert_eq!(saved, payload, "resumed file must match the source");

    // Only the last 15 MiB was transferred (base64 ~= 21 MB), not the whole file
    // (base64 of 25 MiB would be ~35 MB).
    let sent = counter.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        sent < 25 * 1024 * 1024,
        "resume should skip the matched prefix, but {sent} bytes were sent"
    );

    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}

/// The destination is already complete: the prefix hash matches everything and
/// no payload is sent at all.
#[test]
fn resume_when_file_is_already_complete() {
    set_affected_by_windows(false);

    let payload: Vec<u8> = (0u8..=255).cycle().take(64 * 1024).collect();
    let src_dir = temp_dir("complete-src");
    let dst_dir = temp_dir("complete-dst");
    let src_path = write_source(&src_dir, "complete.bin", &payload);
    let mut files = check_paths_readable(std::slice::from_ref(&src_path), false).unwrap();
    std::fs::write(dst_dir.join("complete.bin"), &payload).unwrap();

    let (mut server, mut client) = connected_pair();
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
    let mut opts = options(false);
    opts.overwrite = true;
    server.send_config(&act, &opts).unwrap();
    let names = server.recv_files(&dst_dir).unwrap();
    server.recv_exit().unwrap();
    let remote_names = client_thread.join().unwrap();

    assert_eq!(remote_names, vec!["complete.bin".to_string()]);
    assert_eq!(names, vec!["complete.bin".to_string()]);
    assert_eq!(
        std::fs::read(dst_dir.join("complete.bin")).unwrap(),
        payload
    );

    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}

/// Build a small tree: `dir/a.txt`, `dir/sub/b.bin`, `dir/empty/`.
fn make_tree(root: &Path, tag: &str) -> PathBuf {
    let dir = root.join(tag);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    std::fs::write(dir.join("a.txt"), b"hello from a\n").unwrap();
    let expected: Vec<u8> = (0u8..=255).cycle().take(70_000).collect();
    std::fs::write(dir.join("sub/b.bin"), &expected).unwrap();
    dir
}

fn assert_tree(root: &Path, tag: &str) {
    let dir = root.join(tag);
    assert_eq!(
        std::fs::read(dir.join("a.txt")).unwrap(),
        b"hello from a\n",
        "a.txt mismatch"
    );
    let expected: Vec<u8> = (0u8..=255).cycle().take(70_000).collect();
    assert_eq!(
        std::fs::read(dir.join("sub/b.bin")).unwrap(),
        expected,
        "sub/b.bin mismatch"
    );
    assert!(dir.join("empty").is_dir(), "empty directory lost");
}

/// Directory upload: the client archives the tree, the server unpacks it.
#[test]
fn directory_client_to_server() {
    set_affected_by_windows(false);

    let src_root = temp_dir("dir-up-src");
    let dst_root = temp_dir("dir-up-dst");
    let tree = make_tree(&src_root, "tree");
    let mut files = check_paths_readable(&[tree.to_string_lossy().into_owned()], true).unwrap();
    assert_eq!(files[0].rel_path, vec!["tree".to_string()]);

    let (mut server, mut client) = connected_pair();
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
    server.send_config(&act, &options(false)).unwrap();
    let names = server.recv_files(&dst_root).unwrap();
    server.recv_exit().unwrap();
    let remote_names = client_thread.join().unwrap();

    assert_eq!(remote_names, vec!["tree".to_string()]);
    assert_eq!(names, vec!["tree".to_string()]);
    assert_tree(&dst_root, "tree");

    let _ = std::fs::remove_dir_all(&src_root);
    let _ = std::fs::remove_dir_all(&dst_root);
}

/// Directory download: the server archives the tree, the client unpacks it.
#[test]
fn directory_server_to_client() {
    set_affected_by_windows(false);

    let src_root = temp_dir("dir-down-src");
    let dst_root = temp_dir("dir-down-dst");
    let tree = make_tree(&src_root, "tree");
    let mut files = check_paths_readable(&[tree.to_string_lossy().into_owned()], true).unwrap();

    let (mut server, mut client) = connected_pair();
    let client_thread = thread::spawn({
        let dst_root = dst_root.clone();
        move || {
            client
                .send_action(true, Some(&TrzszVersion::parse("1.2.0").unwrap()), false)
                .unwrap();
            client.recv_config().unwrap();
            let names = client.recv_files(&dst_root).unwrap();
            client.client_exit(&format_saved_files(&names, "")).unwrap();
            names
        }
    });

    let act = server.recv_action().unwrap();
    server.send_config(&act, &options(false)).unwrap();
    server.send_files(&mut files).unwrap();
    server.recv_exit().unwrap();
    let names = client_thread.join().unwrap();

    assert_eq!(names, vec!["tree".to_string()]);
    assert_tree(&dst_root, "tree");

    let _ = std::fs::remove_dir_all(&src_root);
    let _ = std::fs::remove_dir_all(&dst_root);
}

/// Tunnel mode: after the hello handshake the protocol moves onto a TCP stream.
#[test]
fn tunnel_transfer_over_tcp() {
    set_affected_by_windows(false);

    let src_dir = temp_dir("tunnel-src");
    let dst_dir = temp_dir("tunnel-dst");
    let payload: Vec<u8> = (0u8..=255).cycle().take(300_000).collect();
    let src_path = write_source(&src_dir, "tunnel.bin", &payload);
    let mut files = check_paths_readable(std::slice::from_ref(&src_path), false).unwrap();

    let (mut server, mut client) = connected_pair();
    let unique_id = "1680000000000";
    let (listener, port) = Transfer::listen_for_tunnel().expect("bind a loopback listener");
    server.accept_on_tunnel(listener, unique_id, port);
    client.connect_to_tunnel(
        |port| std::net::TcpStream::connect(("127.0.0.1", port)).ok(),
        unique_id,
        port,
    );
    assert!(client.tunnel_connected(), "client tunnel handshake failed");

    let client_thread = thread::spawn(move || {
        client
            .send_action(true, Some(&TrzszVersion::parse("1.2.0").unwrap()), false)
            .unwrap();
        let cfg = client.recv_config().unwrap();
        assert!(cfg.binary, "tunnel forces binary mode");
        let names = client.send_files(&mut files).unwrap();
        client.client_exit(&format_saved_files(&names, "")).unwrap();
        names
    });

    let act = server.recv_action().expect("ACT travels over the tunnel");
    assert!(act.tunnel_connected);
    assert!(server.tunnel_connected());
    server.send_config(&act, &options(false)).unwrap();
    let names = server.recv_files(&dst_dir).unwrap();
    server.recv_exit().unwrap();
    let remote_names = client_thread.join().unwrap();

    assert_eq!(remote_names, vec!["tunnel.bin".to_string()]);
    assert_eq!(names, vec!["tunnel.bin".to_string()]);
    assert_eq!(std::fs::read(dst_dir.join("tunnel.bin")).unwrap(), payload);

    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}

/// `-f` is only announced to the peer inside a tunnel (Go `sendConfig`).
#[test]
fn fork_flag_is_sent_over_the_tunnel() {
    set_affected_by_windows(false);

    let (mut server, mut client) = connected_pair();
    let unique_id = "1680000000001";
    let (listener, port) = Transfer::listen_for_tunnel().expect("bind a loopback listener");
    server.accept_on_tunnel(listener, unique_id, port);
    client.connect_to_tunnel(
        |port| std::net::TcpStream::connect(("127.0.0.1", port)).ok(),
        unique_id,
        port,
    );
    assert!(client.tunnel_connected());

    let client_thread = thread::spawn(move || {
        client
            .send_action(true, Some(&TrzszVersion::parse("1.2.0").unwrap()), false)
            .unwrap();
        client.recv_config().unwrap();
        client.client_exit("done").unwrap();
    });

    let act = server.recv_action().unwrap();
    let mut opts = options(false);
    opts.fork = true;
    server.send_config(&act, &opts).unwrap();
    let cfg = server.config().clone();
    assert!(cfg.fork, "fork must be announced over the tunnel");
    assert!(cfg.quiet, "fork implies quiet");

    // The server side is the one that forks to the background.
    assert_eq!(server.recv_exit().unwrap(), "done");
    client_thread.join().unwrap();
    assert!(
        !std::env::var("TRZSZ-FORK-BACKGROUND")
            .map(|v| v == "TRUE")
            .unwrap_or(false)
    );
}

/// Pseudo-random, incompressible payload (deterministic).
fn incompressible(len: usize) -> Vec<u8> {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state & 0xff) as u8
        })
        .collect()
}

/// Streaming sender, incompressible payload (>= 3 blocks so the profitability
/// probe runs), base64 mode with a size that is not a multiple of 3.
#[test]
fn streaming_incompressible_base64() {
    let payload = incompressible(300_001);
    let names = run_client_to_server(false, 4, &payload, "random.bin");
    assert_eq!(names, vec!["random.bin".to_string()]);
}

/// Streaming sender, incompressible payload in binary mode.
#[test]
fn streaming_incompressible_binary() {
    let payload = incompressible(300_000);
    let names = run_client_to_server(true, 4, &payload, "random-bin.bin");
    assert_eq!(names, vec!["random-bin.bin".to_string()]);
}

/// Streaming sender with compression: the profitability probe says "yes" and
/// the zstd stream is produced piece by piece.
#[test]
fn streaming_compressible() {
    let payload: Vec<u8> = b"trzsz streaming test line\n".repeat(120_000);
    let names = run_client_to_server(false, 4, &payload, "text.log");
    assert_eq!(names, vec!["text.log".to_string()]);
}
