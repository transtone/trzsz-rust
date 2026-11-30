//! WP5: the tmux control mode (`tmux -CC`) transfer path, driven with frames
//! captured from a real session instead of a live tmux.

use std::io::Write;
use std::sync::{Arc, Mutex};

use trzsz::proto::transfer::Transfer;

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

fn transfer() -> (Transfer, Sink) {
    let sink = Sink::default();
    let transfer = Transfer::new(Box::new(sink.clone()));
    (transfer, sink)
}

fn written(sink: &Sink) -> Vec<u8> {
    sink.0.lock().unwrap().clone()
}

/// `%output` frames for our pane land in the transfer buffer, unescaped.
#[test]
fn pane_output_is_decoded_into_the_buffer() {
    let (mut transfer, _sink) = transfer();
    transfer.set_tmux_pane_id("%3");
    transfer.add_received_data(b"%output %3 hello\\015\\012\r\n".to_vec());
    let data = transfer.buffer_mut().pop_buffer().expect("buffered data");
    assert_eq!(data, b"hello\r\n");
}

/// Output from another pane is not ours: it must not reach the buffer.
#[test]
fn other_panes_do_not_enter_the_buffer() {
    let (mut transfer, _sink) = transfer();
    transfer.set_tmux_pane_id("%3");
    transfer.add_received_data(b"%output %9 not-mine\r\n".to_vec());
    assert!(transfer.buffer_mut().pop_buffer().is_none());
}

/// Split frames are reassembled across reads.
#[test]
fn partial_frames_are_reassembled() {
    let (mut transfer, _sink) = transfer();
    transfer.set_tmux_pane_id("%3");
    transfer.add_received_data(b"%output %3 ab".to_vec());
    assert!(transfer.buffer_mut().pop_buffer().is_none());
    transfer.add_received_data(b"cd\r\n".to_vec());
    assert_eq!(transfer.buffer_mut().pop_buffer().unwrap(), b"abcd");
}

/// Writes become `send` commands, one per literal / hex run.
#[test]
fn transfer_writes_become_send_commands() {
    let (mut transfer, sink) = transfer();
    transfer.set_tmux_pane_id("%3");
    transfer.write_all(b"#SUCC:0/1\r\n").unwrap();
    let out = written(&sink);
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("send -lt%3 SUCC:0/1\r"), "{text:?}");
    // `#` and CR/LF are not literal characters, so they travel as hex.
    assert!(text.contains("send -t%3 0x23\r"), "{text:?}");
    assert!(text.contains("send -t%3 0xd 0xa\r"), "{text:?}");
}

/// A `%begin/%end` pair with the input-ack flag is swallowed, not forwarded.
#[test]
fn input_acks_are_matched_and_swallowed() {
    let (mut transfer, _sink) = transfer();
    transfer.set_tmux_pane_id("%3");
    transfer.write_all(b"abc").unwrap();
    assert_eq!(transfer.tmux_pending_acks(), 1);
    transfer.add_received_data(b"%begin 1700000000 12 1\r\n%end 1700000000 12 1\r\n".to_vec());
    assert_eq!(transfer.tmux_pending_acks(), 0, "ack should be consumed");
    assert!(transfer.buffer_mut().pop_buffer().is_none());
}

/// Without a pane id the plain path is untouched: no framing, no buffering.
#[test]
fn no_pane_id_means_no_framing() {
    let (mut transfer, sink) = transfer();
    transfer.write_all(b"#SUCC:0/1\r\n").unwrap();
    assert_eq!(written(&sink), b"#SUCC:0/1\r\n".to_vec());
    assert_eq!(transfer.tmux_pending_acks(), 0);
}
