//! Tunnel transfers between two in-process `Transfer`s: the server listens on
//! a local port, the client dials it through a connector, and the protocol —
//! including `ACT` — has to move onto that TCP stream.
//!
//! tssh always installs a tunnel connector, so this path is the one a real
//! `tssh` client uses against our `trz` / `tsz`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use crossbeam_channel::Sender;

use trzsz::TrzszBuffer;
use trzsz::TrzszVersion;
use trzsz::proto::source_file::{check_paths_readable, format_saved_files};
use trzsz::proto::transfer::{SendConfigOptions, Transfer};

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

fn options() -> SendConfigOptions {
    SendConfigOptions {
        quiet: true,
        binary: false,
        directory: false,
        overwrite: true,
        fork: false,
        bufsize: 512 * 1024,
        timeout: 20,
        compress: 2,
        escape_chars: Vec::new(),
        client_files: Vec::new(),
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "trzsz-rs-tunnel-{tag}-{}-{}",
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

/// Upload over a tunnel: `ACT`, `CFG` and every chunk travel on the TCP stream.
///
/// Known broken: the receiver pulls `ACT` off the tunnel but the peers then stop
/// seeing each other's lines (a real `tssh` client hangs the same way), which is
/// why `trz`/`tsz` only announce a tunnel port with `TRZSZ_TUNNEL=1`.
#[ignore = "tunnel transfers hang; see RUST_PORT_PLAN.md §9"]
#[test]
fn upload_over_a_tunnel() {
    let payload = incompressible(200_000);
    let src_dir = temp_dir("src");
    let dst_dir = temp_dir("dst");
    let src_path = write_source(&src_dir, "tunnel.bin", &payload);
    let mut files = check_paths_readable(std::slice::from_ref(&src_path), false).unwrap();

    let unique_id = "9609821272310";
    let (listener, port) = Transfer::listen_for_tunnel().expect("tunnel listener");

    let server_buffer = TrzszBuffer::new();
    let client_buffer = TrzszBuffer::new();
    let to_server = server_buffer.sender();
    let to_client = client_buffer.sender();
    let mut server = Transfer::new_with_buffer(server_buffer, Box::new(ChanWriter(to_client)));
    let mut client = Transfer::new_with_buffer(client_buffer, Box::new(ChanWriter(to_server)));
    server.accept_on_tunnel(listener, unique_id, port);

    // The client dials the server's tunnel port, like tssh's connector.
    let connector =
        move |requested: u16| std::net::TcpStream::connect(("127.0.0.1", requested)).ok();
    client.connect_to_tunnel(connector, unique_id, port);
    assert!(client.tunnel_connected(), "client tunnel did not connect");

    let client_thread = thread::spawn(move || {
        client
            .send_action(true, Some(&TrzszVersion::parse("1.2.0").unwrap()), false)
            .expect("send ACT");
        client.recv_config().expect("recv CFG");
        let names = client.send_files(&mut files).expect("send files");
        client.client_exit(&format_saved_files(&names, "")).unwrap();
        names
    });

    let act = server.recv_action().expect("recv ACT");
    assert!(act.confirm);
    assert!(server.tunnel_connected(), "server tunnel not taken");
    server.send_config(&act, &options()).expect("send CFG");
    let names = server.recv_files(&dst_dir).expect("recv files");
    let _ = server.recv_exit();

    assert_eq!(names, vec!["tunnel.bin".to_string()]);
    assert_eq!(client_thread.join().unwrap(), names);
    assert_eq!(std::fs::read(dst_dir.join("tunnel.bin")).unwrap(), payload);

    server.cleanup();
    thread::sleep(Duration::from_millis(100));
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&dst_dir);
}
