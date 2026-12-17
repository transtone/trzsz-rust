//! The filter loop over in-memory streams: pass-through, transfer hand-off and
//! termination. No terminal, no pty, no tmux.

use std::io::{Cursor, Write};
use std::sync::{Arc, Mutex};

use trzsz::filter::{FilterOptions, TrzszFilter};

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn filter(server_output: &[u8]) -> (TrzszFilter, Sink, Sink) {
    let client = Sink::default();
    let server = Sink::default();
    let filter = TrzszFilter::new(
        Box::new(Cursor::new(Vec::<u8>::new())),
        Box::new(client.clone()),
        Box::new(server.clone()),
        Box::new(Cursor::new(server_output.to_vec())),
        FilterOptions {
            // One second, not the default: a transfer whose peer never answers
            // (the tunnel tests below) must not sit out the 20 s deadline here.
            // The deadline is whole seconds on the wire, so nothing shorter
            // would be honoured.
            timeout: std::time::Duration::from_secs(1),
            ..FilterOptions::default()
        },
    );
    (filter, client, server)
}

/// Plain server output is copied to the client and the loop ends when the
/// server stream ends.
#[test]
fn passes_output_through_and_returns() {
    let (mut filter, client, _server) = filter(b"hello\r\nworld\r\n");
    filter.run().expect("filter run");
    assert_eq!(
        String::from_utf8_lossy(&client.0.lock().unwrap()),
        "hello\r\nworld\r\n"
    );
}

/// `close()` stops the loop without consuming the server stream.
#[test]
fn close_stops_the_loop() {
    let (mut filter, client, _server) = filter(b"unread");
    filter.close();
    filter.run().expect("filter run");
    assert!(client.0.lock().unwrap().is_empty());
}

/// A trigger that advertises a tunnel port, with a connector that cannot open
/// it: Go's `handleTrzsz` dials the tunnel and carries on over the terminal
/// stream either way, so the transfer must not be cancelled here. Nothing is
/// written to the *client* beyond what the server sent (the trigger itself stays
/// swallowed), while the protocol lines go to the server as usual.
#[test]
fn an_unreachable_tunnel_falls_back_to_the_terminal_stream() {
    use trzsz::relay::TunnelConnector;

    // The trigger a `tsz` writes: `::TRZSZ:TRANSFER:S:<version>:<id>:<port>`.
    let trigger = "\u{3a}\u{3a}TRZSZ:TRANSFER:S:1.2.13:1680000000000:43210\r\n";
    let (mut filter, client, server) = filter(trigger.as_bytes());
    let connector: TunnelConnector = Arc::new(|_port: u16| None);
    filter.set_tunnel_connector(connector);
    filter.run().expect("filter run");

    // The handshake continued instead of declining (`confirm=false`): the
    // transfer wrote its `ACT` into the terminal stream, which is how it works
    // without a tunnel-capable peer at all.
    let written = String::from_utf8_lossy(&server.0.lock().unwrap()).into_owned();
    assert!(
        written.contains("#ACT:"),
        "the transfer must carry on over the terminal stream, got {written:?}"
    );
    let shown = String::from_utf8_lossy(&client.0.lock().unwrap()).into_owned();
    assert!(!shown.contains("TRZSZ:TRANSFER"), "shown {shown:?}");
}

/// A re-rendering multiplexer (zellij) replays its pane, so the trigger line
/// comes back on every repaint. Handling it again would dial the tunnel again
/// and write another `ACT` into the pane, which makes the multiplexer repaint
/// again: the flood that only stopped on the transfer timeout.
#[test]
fn a_replayed_trigger_is_handled_once() {
    use trzsz::relay::TunnelConnector;

    /// Hands out one repaint per read, like a multiplexer replaying the pane.
    struct Repaints {
        line: Vec<u8>,
        left: usize,
    }

    impl std::io::Read for Repaints {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.left == 0 {
                return Ok(0);
            }
            self.left -= 1;
            let n = self.line.len().min(buf.len());
            buf[..n].copy_from_slice(&self.line[..n]);
            Ok(n)
        }
    }

    let trigger = "::TRZSZ:TRANSFER:S:1.2.13:1680000000000:43210\r\n";
    let client = Sink::default();
    let server = Sink::default();
    let mut filter = TrzszFilter::new(
        Box::new(Cursor::new(Vec::<u8>::new())),
        Box::new(client.clone()),
        Box::new(server.clone()),
        Box::new(Repaints {
            line: trigger.as_bytes().to_vec(),
            left: 5,
        }),
        FilterOptions {
            // The peer never answers, so the transfer ends on its own deadline.
            timeout: std::time::Duration::from_secs(1),
            ..FilterOptions::default()
        },
    );
    let connector: TunnelConnector = Arc::new(|_port: u16| None);
    filter.set_tunnel_connector(connector);
    filter.run().expect("filter run");

    // One `ACT` for one transfer: the four repaints must not each start one.
    let written = String::from_utf8_lossy(&server.0.lock().unwrap()).into_owned();
    assert_eq!(
        written.matches("#ACT:").count(),
        1,
        "a replayed trigger must be handled once, got {written:?}"
    );
    let shown = String::from_utf8_lossy(&client.0.lock().unwrap()).into_owned();
    assert!(
        !shown.contains("TRZSZ:TRANSFER"),
        "the trigger must not reach the screen: {shown:?}"
    );
}

/// The trigger can straddle two reads. Its prefix must not reach the screen in
/// the meantime: inside zellij that showed up as a stray `::TRZSZ:TRAN` line.
#[test]
fn a_trigger_split_across_reads_never_leaks_its_prefix() {
    use trzsz::relay::TunnelConnector;

    struct Chunks {
        chunks: Vec<Vec<u8>>,
    }

    impl std::io::Read for Chunks {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.chunks.is_empty() {
                return Ok(0);
            }
            let chunk = self.chunks.remove(0);
            let n = chunk.len().min(buf.len());
            buf[..n].copy_from_slice(&chunk[..n]);
            Ok(n)
        }
    }

    let client = Sink::default();
    let server = Sink::default();
    let mut filter = TrzszFilter::new(
        Box::new(Cursor::new(Vec::<u8>::new())),
        Box::new(client.clone()),
        Box::new(server.clone()),
        Box::new(Chunks {
            chunks: vec![
                b"$ trz\r\n::TRZSZ:TRAN".to_vec(),
                b"SFER:R:1.2.13:1680000000000:43210\r\n".to_vec(),
            ],
        }),
        FilterOptions {
            timeout: std::time::Duration::from_secs(1),
            ..FilterOptions::default()
        },
    );
    let connector: TunnelConnector = Arc::new(|_port: u16| None);
    filter.set_tunnel_connector(connector);
    filter.run().expect("filter run");

    let shown = String::from_utf8_lossy(&client.0.lock().unwrap()).into_owned();
    assert!(
        shown.starts_with("$ trz\r\n"),
        "ordinary output must still be forwarded: {shown:?}"
    );
    assert!(
        !shown.contains("TRZSZ"),
        "no part of the trigger may reach the screen: {shown:?}"
    );
    let written = String::from_utf8_lossy(&server.0.lock().unwrap()).into_owned();
    assert!(
        written.contains("#ACT:"),
        "the split trigger must still start the transfer: {written:?}"
    );
}
