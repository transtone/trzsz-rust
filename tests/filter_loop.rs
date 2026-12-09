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
        FilterOptions::default(),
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
/// it: nothing is written back to the terminal. That line used to be the decline
/// (`confirm=false`), but the terminal is not byte-transparent when a tunnel is
/// advertised — a multiplexer replays it, and in scroll mode its characters land
/// as keystrokes.
#[test]
fn an_unreachable_tunnel_writes_nothing_back() {
    use trzsz::relay::TunnelConnector;

    // The trigger a `tsz` writes: `::TRZSZ:TRANSFER:S:<version>:<id>:<port>`.
    let trigger = "\u{3a}\u{3a}TRZSZ:TRANSFER:S:1.2.13:1680000000000:43210\r\n";
    let (mut filter, client, server) = filter(trigger.as_bytes());
    let connector: TunnelConnector = Arc::new(|_port: u16| None);
    filter.set_tunnel_connector(connector);
    filter.run().expect("filter run");

    let written = String::from_utf8_lossy(&server.0.lock().unwrap()).into_owned();
    assert!(
        written.is_empty(),
        "no protocol line may reach the terminal, got {written:?}"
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
        FilterOptions::default(),
    );
    // The tunnel cannot be dialled: the decline path is what wrote `ACT` back
    // into the pane, one line per repaint.
    let connector: TunnelConnector = Arc::new(|_port: u16| None);
    filter.set_tunnel_connector(connector);
    filter.run().expect("filter run");

    let written = String::from_utf8_lossy(&server.0.lock().unwrap()).into_owned();
    assert!(
        written.is_empty(),
        "a replayed trigger must write nothing back, got {written:?}"
    );
    let shown = String::from_utf8_lossy(&client.0.lock().unwrap()).into_owned();
    assert!(
        !shown.contains("TRZSZ:TRANSFER"),
        "the trigger must not reach the screen: {shown:?}"
    );
}
