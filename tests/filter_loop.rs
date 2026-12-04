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
/// it: the transfer must be declined instead of waiting for a `CFG` that the
/// server will never send over the terminal (tssh inside tmux/zellij used to
/// hang here, with the keyboard dead).
#[test]
fn an_unreachable_tunnel_declines_the_transfer() {
    use trzsz::relay::TunnelConnector;

    // #ACT is answered with a CFG by a real server; this one sends nothing,
    // which is exactly the deadlock: without the decline the client would wait.
    // The trigger a `tsz` writes: `::TRZSZ:TRANSFER:S:<version>:<id>:<port>`.
    let trigger = "\u{3a}\u{3a}TRZSZ:TRANSFER:S:1.2.13:1680000000000:43210\r\n";
    let (mut filter, _client, server) = filter(trigger.as_bytes());
    let connector: TunnelConnector = Arc::new(|_port: u16| None);
    filter.set_tunnel_connector(connector);
    filter.run().expect("filter run");

    let written = String::from_utf8_lossy(&server.0.lock().unwrap()).into_owned();
    // The action is compressed and base64 encoded, so decode before looking for
    // `confirm`.
    let payload = written.split("#ACT:").nth(1).expect("an ACT line").trim();
    let decoded = trzsz::proto::decode_string(payload).expect("decode ACT");
    let action = String::from_utf8_lossy(&decoded);
    assert!(
        action.contains("\"confirm\":false"),
        "the client should decline, decoded {action:?}"
    );
}
