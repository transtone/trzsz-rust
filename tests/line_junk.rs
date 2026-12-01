//! A peer may terminate protocol lines with `!` (the Windows protocol) even
//! when we read plain `\n`-terminated lines, e.g. a stale client or a terminal
//! that injects the byte. Go leaves the `!` in the payload and the handshake
//! dies with a base64 error ("Invalid symbol 33"); we trim it.

use crossbeam_channel::Sender;
use trzsz::TrzszBuffer;
use trzsz::proto::encoding::encode_bytes;
use trzsz::proto::transfer::Transfer;

struct ChanWriter(Sender<Vec<u8>>);

impl std::io::Write for ChanWriter {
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

fn new_transfer() -> Transfer {
    let buffer = TrzszBuffer::new();
    let (tx, rx) = crossbeam_channel::unbounded();
    // Keep the receiver alive: the transfer never writes in these tests.
    std::mem::forget(rx);
    Transfer::new_with_buffer(buffer, Box::new(ChanWriter(tx)))
}

#[test]
fn act_with_a_trailing_bang_is_accepted() {
    let mut transfer = new_transfer();
    let action = r#"{"lang":"go","version":"1.2.0","confirm":true,"newline":"!\n","protocol":4,"binary":false}"#;
    let line = format!("#ACT:{}!\n", encode_bytes(action.as_bytes()));
    transfer.add_received_data(line.into_bytes());

    let parsed = transfer.recv_action().expect("ACT with a trailing !");
    assert!(parsed.confirm);
    assert_eq!(parsed.newline, "!\n");
}

#[test]
fn data_length_with_a_trailing_bang_is_trimmed() {
    let mut transfer = new_transfer();
    transfer.add_received_data(b"#COMP:true!\n".to_vec());
    assert_eq!(
        transfer.recv_check("COMP", false, None).expect("COMP"),
        "true"
    );
}

#[test]
fn succ_with_a_trailing_cr_is_trimmed() {
    // A CR only survives on the plain (non-Windows) read path.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    trzsz::proto::transfer::set_affected_by_windows(false);
    let mut transfer = new_transfer();
    transfer.add_received_data(b"#SUCC:1024/512\r\n".to_vec());
    let value = transfer.recv_check("SUCC", false, None).expect("SUCC");
    trzsz::proto::transfer::set_affected_by_windows(cfg!(windows));
    assert_eq!(value, "1024/512");
}
