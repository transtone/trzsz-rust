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
