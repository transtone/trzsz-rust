//! Port of `trzsz/relay.go` (standby relay): forward the client ⇄ server byte
//! stream and re-write the `ACT` / `CFG` handshake in between.
//!
//! The relay never terminates the protocol itself; it only adjusts the action
//! (no binary mode without a tunnel, protocol clamped to what we speak) and the
//! config (tmux output junk / pane width), exactly like Go's `handshake()`.

use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

use crate::proto::encoding::{decode_string, encode_bytes};
use crate::proto::transfer::PROTOCOL_VERSION;

/// Go's `tmuxModeType`, limited to what the relay cares about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TmuxMode {
    NoTmux,
    Normal,
    Control,
}

/// Port of `TrzszRelay.handshake` for the client → server `ACT` line.
///
/// Returns the payload to forward, or `None` when the line should be dropped.
pub fn rewrite_client_action(payload: &str) -> Option<String> {
    let text = decode_string(payload).ok()?;
    let mut action: Value = serde_json::from_slice(&text).ok()?;

    let tunnel = action
        .get("tunnel")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !tunnel {
        action["binary"] = Value::Bool(false);
    }
    let protocol = action
        .get("protocol")
        .and_then(Value::as_i64)
        .unwrap_or_default();
    if protocol > i64::from(PROTOCOL_VERSION) {
        action["protocol"] = Value::from(PROTOCOL_VERSION);
    }
    let rewritten = serde_json::to_vec(&action).ok()?;
    Some(encode_bytes(&rewritten))
}

/// Port of `TrzszRelay.handshake` for the server → client `CFG` line.
pub fn rewrite_server_config(
    payload: &str,
    tmux_mode: TmuxMode,
    pane_width: i32,
) -> Option<String> {
    let text = decode_string(payload).ok()?;
    let mut config: Value = serde_json::from_slice(&text).ok()?;

    if tmux_mode == TmuxMode::Normal {
        config["tmux_output_junk"] = Value::Bool(true);
    }
    let columns = config
        .get("tmux_pane_width")
        .and_then(Value::as_i64)
        .unwrap_or_default();
    if columns <= 0 && pane_width > 0 {
        config["tmux_pane_width"] = Value::from(pane_width);
    }
    let rewritten = serde_json::to_vec(&config).ok()?;
    Some(encode_bytes(&rewritten))
}

/// Rewrite a complete protocol line (`#ACT:...`, `#CFG:...`), forwarding the
/// rest untouched.
fn rewrite_line(
    line: &[u8],
    direction: Direction,
    tmux_mode: TmuxMode,
    pane_width: i32,
) -> Vec<u8> {
    let payload = || {
        String::from_utf8_lossy(&line[5..])
            .trim_end_matches(['\r', '\n'])
            .to_string()
    };
    match direction {
        Direction::ToServer if line.starts_with(b"#ACT:") => {
            if let Some(rewritten) = rewrite_client_action(&payload()) {
                return format!("#ACT:{rewritten}\n").into_bytes();
            }
        }
        Direction::ToClient if line.starts_with(b"#CFG:") => {
            if let Some(rewritten) = rewrite_server_config(&payload(), tmux_mode, pane_width) {
                return format!("#CFG:{rewritten}\n").into_bytes();
            }
        }
        _ => {}
    }
    line.to_vec()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    ToServer,
    ToClient,
}

/// Copy one direction, rewriting `ACT` / `CFG` lines on the fly.
fn pump(
    mut input: Box<dyn Read + Send>,
    mut output: Box<dyn Write + Send>,
    direction: Direction,
    tmux_mode: TmuxMode,
    pane_width: i32,
    closed: Arc<AtomicBool>,
) {
    let mut buf = vec![0u8; 32 * 1024];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        let n = match input.read(&mut buf) {
            Ok(0) | Err(_) => {
                closed.store(true, Ordering::SeqCst);
                return;
            }
            Ok(n) => n,
        };

        let mut chunk = std::mem::take(&mut pending);
        chunk.extend_from_slice(&buf[..n]);

        // Only `#`-prefixed lines are rewritten; everything else is forwarded
        // immediately so interactive output is never delayed.
        let mut offset = 0;
        while offset < chunk.len() {
            if chunk[offset] != b'#' {
                let end = chunk[offset..]
                    .iter()
                    .position(|&b| b == b'#')
                    .map(|p| offset + p)
                    .unwrap_or(chunk.len());
                if output.write_all(&chunk[offset..end]).is_err() {
                    closed.store(true, Ordering::SeqCst);
                    return;
                }
                offset = end;
                continue;
            }
            let Some(newline) = chunk[offset..].iter().position(|&b| b == b'\n') else {
                pending = chunk[offset..].to_vec();
                break;
            };
            let end = offset + newline + 1;
            let line = &chunk[offset..end];
            let rewritten = rewrite_line(line, direction, tmux_mode, pane_width);
            if output.write_all(&rewritten).is_err() {
                closed.store(true, Ordering::SeqCst);
                return;
            }
            offset = end;
        }
        if output.flush().is_err() {
            closed.store(true, Ordering::SeqCst);
            return;
        }
    }
}

/// Port of Go `NewTrzszRelay`: start forwarding both directions.
pub fn run_relay(
    client_in: Box<dyn Read + Send>,
    client_out: Box<dyn Write + Send>,
    server_in: Box<dyn Write + Send>,
    server_out: Box<dyn Read + Send>,
    tmux_mode: TmuxMode,
    pane_width: i32,
) {
    let closed = Arc::new(AtomicBool::new(false));

    let upstream_closed = Arc::clone(&closed);
    let _upstream = std::thread::spawn(move || {
        pump(
            client_in,
            server_in,
            Direction::ToServer,
            tmux_mode,
            pane_width,
            upstream_closed,
        )
    });

    let downstream_closed = Arc::clone(&closed);
    let _downstream = std::thread::spawn(move || {
        pump(
            server_out,
            client_out,
            Direction::ToClient,
            tmux_mode,
            pane_width,
            downstream_closed,
        )
    });

    // Go's `NewTrzszRelay` starts the two pumps and returns; the caller keeps
    // running (e.g. `pty.Wait`).
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::transfer::{TransferAction, TransferConfig, set_affected_by_windows};

    fn encode_action(action: &TransferAction) -> String {
        encode_bytes(serde_json::to_string(action).unwrap().as_bytes())
    }

    #[test]
    fn action_loses_binary_without_tunnel() {
        set_affected_by_windows(false);
        let mut action = TransferAction {
            protocol: 9,
            support_binary: true,
            confirm: true,
            ..TransferAction::default()
        };
        let rewritten = rewrite_client_action(&encode_action(&action)).expect("rewritten");
        let text = decode_string(&rewritten).unwrap();
        let parsed: Value = serde_json::from_slice(&text).unwrap();
        assert_eq!(parsed["binary"], false);
        assert_eq!(parsed["protocol"], PROTOCOL_VERSION);

        // A tunnel keeps binary mode.
        action.tunnel_connected = true;
        let rewritten = rewrite_client_action(&encode_action(&action)).expect("rewritten");
        let text = decode_string(&rewritten).unwrap();
        let parsed: Value = serde_json::from_slice(&text).unwrap();
        assert_eq!(parsed["binary"], true);
    }

    #[test]
    fn config_gets_tmux_hints() {
        set_affected_by_windows(false);
        let config = TransferConfig {
            protocol: 4,
            ..TransferConfig::default()
        };
        let payload = encode_bytes(serde_json::to_string(&config).unwrap().as_bytes());

        let rewritten = rewrite_server_config(&payload, TmuxMode::Normal, 120).expect("rewritten");
        let text = decode_string(&rewritten).unwrap();
        let parsed: Value = serde_json::from_slice(&text).unwrap();
        assert_eq!(parsed["tmux_output_junk"], true);
        assert_eq!(parsed["tmux_pane_width"], 120);

        let rewritten = rewrite_server_config(&payload, TmuxMode::NoTmux, 0).expect("rewritten");
        let text = decode_string(&rewritten).unwrap();
        let parsed: Value = serde_json::from_slice(&text).unwrap();
        assert_eq!(parsed["tmux_output_junk"], false);
    }

    #[test]
    fn forwards_and_rewrites_through_the_pump() {
        set_affected_by_windows(false);
        let (client_to_relay, mut client_writer) = std::io::pipe().expect("pipe");
        let (mut server_reader, relay_to_server) = std::io::pipe().expect("pipe");
        let (server_to_relay, mut server_writer) = std::io::pipe().expect("pipe");
        let (mut client_reader, relay_to_client) = std::io::pipe().expect("pipe");

        run_relay(
            Box::new(client_to_relay),
            Box::new(relay_to_client),
            Box::new(relay_to_server),
            Box::new(server_to_relay),
            TmuxMode::NoTmux,
            0,
        );

        let action = TransferAction {
            protocol: 4,
            support_binary: true,
            confirm: true,
            ..TransferAction::default()
        };
        client_writer
            .write_all(format!("hello #ACT:{}\r\n", encode_action(&action)).as_bytes())
            .unwrap();
        client_writer.flush().unwrap();

        let mut got = vec![0u8; 4096];
        let mut forwarded = String::new();
        while !forwarded.contains("#ACT:") || !forwarded.ends_with('\n') {
            let n = server_reader.read(&mut got).unwrap();
            assert!(n > 0, "relay closed early: {forwarded:?}");
            forwarded.push_str(&String::from_utf8_lossy(&got[..n]));
        }
        assert!(forwarded.starts_with("hello #ACT:"), "{forwarded:?}");
        let payload = forwarded.split("#ACT:").nth(1).unwrap().trim();
        let decoded = decode_string(payload).unwrap();
        let parsed: Value = serde_json::from_slice(&decoded).unwrap();
        assert_eq!(parsed["binary"], false);

        // Server → client passes through untouched.
        server_writer.write_all(b"plain output\n").unwrap();
        server_writer.flush().unwrap();
        let mut echoed = String::new();
        while !echoed.ends_with('\n') {
            let n = client_reader.read(&mut got).unwrap();
            assert!(n > 0, "relay closed early: {echoed:?}");
            echoed.push_str(&String::from_utf8_lossy(&got[..n]));
        }
        assert_eq!(echoed, "plain output\n");

        drop(client_writer);
        drop(server_writer);
    }
}
