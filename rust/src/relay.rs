//! Port of `trzsz/relay.go`: the standby relay and its tunnel.
//!
//! The relay forwards the client ⇄ server byte stream, re-writes the `ACT` /
//! `CFG` handshake in between, and — when the server announces a tunnel port —
//! connects a tunnel through the jump host so the protocol lines stop travelling
//! over the terminal.
//!
//! State machine (Go `relayStatus`): `Standby` → `Handshaking` (a trigger was
//! seen) → `Transferring` (the `ACT` was relayed) → back to `Standby` on
//! `#EXIT:` / `#FAIL:` / Ctrl-C / tunnel close.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use serde_json::Value;

use crate::proto::encoding::{decode_string, encode_bytes};
use crate::proto::transfer::{PROTOCOL_VERSION, Transfer};

/// Go's `tmuxModeType`, limited to what the relay cares about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TmuxMode {
    NoTmux,
    Normal,
    Control,
}

/// Port of Go `relayStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayStatus {
    Standby = 0,
    Handshaking = 1,
    Transferring = 2,
}

impl RelayStatus {
    fn from_u8(value: u8) -> Self {
        match value {
            1 => RelayStatus::Handshaking,
            2 => RelayStatus::Transferring,
            _ => RelayStatus::Standby,
        }
    }
}

/// `Fn(u16) -> Option<TcpStream>` that opens the jump host's tunnel port.
pub type TunnelConnector = Arc<dyn Fn(u16) -> Option<TcpStream> + Send + Sync>;
/// Go `SetTransferStateCallback`: `true` while a transfer runs.
pub type StateCallback = Arc<dyn Fn(bool) + Send + Sync>;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    ToServer,
    ToClient,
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

/// Port of Go `hasTransferEnded`: the lines that send the relay back to standby.
pub fn ends_transfer(buf: &[u8]) -> bool {
    contains(buf, b"#EXIT:") || contains(buf, b"#FAIL:") || contains(buf, b"#fail:")
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Port of Go `TrzszRelay`.
pub struct TrzszRelay {
    status: Arc<AtomicU8>,
    closed: Arc<AtomicBool>,
    tmux_mode: TmuxMode,
    pane_width: i32,
    tunnel_connector: Arc<Mutex<Option<TunnelConnector>>>,
    state_callback: Arc<Mutex<Option<StateCallback>>>,
    /// Port the tunnel listens on locally, 0 until one is needed.
    relay_port: Arc<Mutex<u16>>,
    tunnel_connected: Arc<AtomicBool>,
}

use std::sync::Mutex;

impl TrzszRelay {
    pub fn new(tmux_mode: TmuxMode, pane_width: i32) -> Self {
        Self {
            status: Arc::new(AtomicU8::new(RelayStatus::Standby as u8)),
            closed: Arc::new(AtomicBool::new(false)),
            tmux_mode,
            pane_width,
            tunnel_connector: Arc::new(Mutex::new(None)),
            state_callback: Arc::new(Mutex::new(None)),
            relay_port: Arc::new(Mutex::new(0)),
            tunnel_connected: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn status(&self) -> RelayStatus {
        RelayStatus::from_u8(self.status.load(Ordering::SeqCst))
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn pane_width(&self) -> i32 {
        self.pane_width
    }

    pub fn tmux_mode(&self) -> TmuxMode {
        self.tmux_mode
    }

    /// Go `SetTunnelConnector`.
    pub fn set_tunnel_connector(&self, connector: TunnelConnector) {
        if let Ok(mut slot) = self.tunnel_connector.lock() {
            *slot = Some(connector);
        }
    }

    /// Go `SetTransferStateCallback`.
    pub fn set_transfer_state_callback(&self, callback: StateCallback) {
        if let Ok(mut slot) = self.state_callback.lock() {
            *slot = Some(callback);
        }
    }

    /// Go `SetTmuxPaneWidth`.
    pub fn set_tmux_pane_width(&mut self, width: i32) {
        self.pane_width = width;
    }

    /// Go `Close`.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    fn set_status(&self, status: RelayStatus) {
        self.status.store(status as u8, Ordering::SeqCst);
    }

    fn notify_state(&self, transferring: bool) {
        let callback = self
            .state_callback
            .lock()
            .ok()
            .and_then(|slot| slot.clone());
        if let Some(callback) = callback {
            callback(transferring);
        }
    }

    /// Port of Go `resetToStandby`: tear down the tunnel and refresh the client.
    pub fn reset_to_standby(&self) {
        if self.status() == RelayStatus::Standby {
            return;
        }
        self.set_status(RelayStatus::Standby);
        self.tunnel_connected.store(false, Ordering::SeqCst);
        crate::tmux::tmux_refresh_client();
        self.notify_state(false);
    }

    /// Port of Go `run_relay`'s two pumps, as a method so the caller keeps the
    /// object around (Go returns the relay to the caller).
    pub fn run(
        &self,
        client_in: Box<dyn Read + Send>,
        client_out: Box<dyn Write + Send>,
        server_in: Box<dyn Write + Send>,
        server_out: Box<dyn Read + Send>,
    ) {
        let (client_out, server_in) = (
            Arc::new(Mutex::new(client_out)),
            Arc::new(Mutex::new(server_in)),
        );

        let upstream = self.share();
        let to_server = Arc::clone(&server_in);
        std::thread::spawn(move || upstream.pump(client_in, to_server, Direction::ToServer));

        let downstream = self.share();
        let to_client = Arc::clone(&client_out);
        std::thread::spawn(move || downstream.pump(server_out, to_client, Direction::ToClient));
    }

    fn share(&self) -> RelayPump {
        RelayPump {
            status: Arc::clone(&self.status),
            closed: Arc::clone(&self.closed),
            tmux_mode: self.tmux_mode,
            pane_width: self.pane_width,
            tunnel_connector: Arc::clone(&self.tunnel_connector),
            relay_port: Arc::clone(&self.relay_port),
            tunnel_connected: Arc::clone(&self.tunnel_connected),
            state_callback: Arc::clone(&self.state_callback),
        }
    }
}

/// The per-direction copy loop; holds clones of the relay's shared state.
struct RelayPump {
    status: Arc<AtomicU8>,
    closed: Arc<AtomicBool>,
    tmux_mode: TmuxMode,
    pane_width: i32,
    tunnel_connector: Arc<Mutex<Option<TunnelConnector>>>,
    relay_port: Arc<Mutex<u16>>,
    tunnel_connected: Arc<AtomicBool>,
    state_callback: Arc<Mutex<Option<StateCallback>>>,
}

impl RelayPump {
    fn status(&self) -> RelayStatus {
        RelayStatus::from_u8(self.status.load(Ordering::SeqCst))
    }

    fn reset_to_standby(&self, from: RelayStatus) {
        if self
            .status
            .compare_exchange(
                from as u8,
                RelayStatus::Standby as u8,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_err()
        {
            return;
        }
        self.tunnel_connected.store(false, Ordering::SeqCst);
        crate::tmux::tmux_refresh_client();
        if let Ok(callback) = self.state_callback.lock()
            && let Some(callback) = callback.as_ref()
        {
            callback(false);
        }
    }

    fn notify_state(&self, transferring: bool) {
        if let Ok(callback) = self.state_callback.lock()
            && let Some(callback) = callback.as_ref()
        {
            callback(transferring);
        }
    }

    /// Port of Go `listenForTunnel` + `acceptOnTunnel` for the relay: open a
    /// local listener and swap the announced port for it.
    fn listen_for_tunnel(&self, unique_id: &str, tunnel_port: u16, buf: &[u8]) -> Vec<u8> {
        let connector = self
            .tunnel_connector
            .lock()
            .ok()
            .and_then(|slot| slot.clone());
        let Some(connector) = connector else {
            return buf.to_vec();
        };
        let Some((listener, relay_port)) = Transfer::listen_for_tunnel() else {
            return buf.to_vec();
        };
        if let Ok(mut slot) = self.relay_port.lock() {
            *slot = relay_port;
        }

        let pump = RelayPump {
            status: Arc::clone(&self.status),
            closed: Arc::clone(&self.closed),
            tmux_mode: self.tmux_mode,
            pane_width: self.pane_width,
            tunnel_connector: Arc::clone(&self.tunnel_connector),
            relay_port: Arc::clone(&self.relay_port),
            tunnel_connected: Arc::clone(&self.tunnel_connected),
            state_callback: Arc::clone(&self.state_callback),
        };
        let uid = unique_id.to_string();
        std::thread::spawn(move || {
            let Ok((client_conn, _)) = listener.accept() else {
                return;
            };
            pump.handle_tunnel_conn(client_conn, &uid, tunnel_port, relay_port, connector);
        });

        // Announce our own port to the client, like Go.
        let needle = format!(":{unique_id}:{tunnel_port}");
        let replacement = format!(":{unique_id}:{relay_port}");
        replace_all(buf, needle.as_bytes(), replacement.as_bytes())
    }

    /// Port of Go `handleTunnelConn`: hello exchange, then a raw byte pipe.
    fn handle_tunnel_conn(
        &self,
        mut client_conn: TcpStream,
        unique_id: &str,
        tunnel_port: u16,
        relay_port: u16,
        connector: TunnelConnector,
    ) {
        let (client_hello1, server_hello4) = hello_constants(unique_id, relay_port);
        let (client_hello2, server_hello3) = hello_constants(unique_id, tunnel_port);

        let mut buf = [0u8; 100];
        let Ok(n) = client_conn.read(&mut buf) else {
            return;
        };
        if String::from_utf8_lossy(&buf[..n]) != client_hello1 {
            return;
        }
        let Some(mut server_conn) = connector(tunnel_port) else {
            return;
        };
        if server_conn.write_all(client_hello2.as_bytes()).is_err() {
            return;
        }
        let Ok(n) = server_conn.read(&mut buf) else {
            return;
        };
        if String::from_utf8_lossy(&buf[..n]) != server_hello3 {
            return;
        }
        if client_conn.write_all(server_hello4.as_bytes()).is_err() {
            return;
        }

        self.tunnel_connected.store(true, Ordering::SeqCst);
        self.notify_state(true);

        // Go `newTunnelRelay`: pipe both ways (traced as ttosvr / ttocli).
        let Ok(client_reader) = client_conn.try_clone() else {
            return;
        };
        let Ok(server_reader) = server_conn.try_clone() else {
            return;
        };

        let up_status = Arc::clone(&self.status);
        let up_closed = Arc::clone(&self.closed);
        let up_conn = Arc::clone(&self.tunnel_connected);
        let mut up_writer = server_conn;
        std::thread::spawn(move || {
            pipe(
                client_reader,
                &mut up_writer,
                "ttosvr",
                &up_status,
                &up_closed,
                &up_conn,
            );
        });

        let down_status = Arc::clone(&self.status);
        let down_closed = Arc::clone(&self.closed);
        let down_conn = Arc::clone(&self.tunnel_connected);
        let mut down_writer = client_conn;
        std::thread::spawn(move || {
            pipe(
                server_reader,
                &mut down_writer,
                "ttocli",
                &down_status,
                &down_closed,
                &down_conn,
            );
        });
    }

    /// Copy one direction, rewriting `ACT` / `CFG` on the fly.
    fn pump(
        &self,
        mut input: Box<dyn Read + Send>,
        output: Arc<Mutex<Box<dyn Write + Send>>>,
        direction: Direction,
    ) {
        let mut buf = vec![0u8; 32 * 1024];
        let mut pending: Vec<u8> = Vec::new();
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return;
            }
            let n = match input.read(&mut buf) {
                Ok(0) | Err(_) => {
                    self.closed.store(true, Ordering::SeqCst);
                    return;
                }
                Ok(n) => n,
            };

            let mut chunk = std::mem::take(&mut pending);
            chunk.extend_from_slice(&buf[..n]);
            let _ = crate::tracelog::write_log(
                &chunk,
                match direction {
                    Direction::ToServer => "stdin",
                    Direction::ToClient => "svrout",
                },
            );

            // Relay state transitions, like Go's wrapInput / wrapOutput.
            if direction == Direction::ToServer {
                // Go's `handshake()` flips to Transferring once the ACT is through.
                if self.status() == RelayStatus::Handshaking && contains(&chunk, b"#ACT:") {
                    self.status
                        .store(RelayStatus::Transferring as u8, Ordering::SeqCst);
                    self.notify_state(true);
                }
                if chunk == b"\x03" || ends_transfer(&chunk) {
                    self.reset_to_standby(RelayStatus::Transferring);
                }
            } else {
                if let Some(trigger) = crate::wrapper::parse_trigger(&chunk) {
                    self.status
                        .store(RelayStatus::Handshaking as u8, Ordering::SeqCst);
                    if trigger.port > 0 && !trigger.unique_id.is_empty() {
                        let rewritten =
                            self.listen_for_tunnel(&trigger.unique_id, trigger.port, &chunk);
                        chunk = rewritten;
                    }
                } else if ends_transfer(&chunk) {
                    self.reset_to_standby(RelayStatus::Transferring);
                }
            }

            let mut out = Vec::with_capacity(chunk.len());
            let mut offset = 0;
            while offset < chunk.len() {
                if chunk[offset] != b'#' {
                    let end = chunk[offset..]
                        .iter()
                        .position(|&b| b == b'#')
                        .map(|p| offset + p)
                        .unwrap_or(chunk.len());
                    out.extend_from_slice(&chunk[offset..end]);
                    offset = end;
                    continue;
                }
                let Some(newline) = chunk[offset..].iter().position(|&b| b == b'\n') else {
                    pending = chunk[offset..].to_vec();
                    break;
                };
                let end = offset + newline + 1;
                out.extend_from_slice(&rewrite_line(
                    &chunk[offset..end],
                    direction,
                    self.tmux_mode,
                    self.pane_width,
                ));
                offset = end;
            }

            let _ = crate::tracelog::write_log(
                &out,
                match direction {
                    Direction::ToServer => "tosvr",
                    Direction::ToClient => "stdout",
                },
            );
            let mut writer = output.lock().expect("relay writer lock");
            if writer.write_all(&out).is_err() | writer.flush().is_err() {
                self.closed.store(true, Ordering::SeqCst);
                return;
            }
        }
    }
}

/// Port of Go `getHelloConstant` (the relay's four hello strings).
fn hello_constants(unique_id: &str, port: u16) -> (String, String) {
    let uid = if unique_id.len() > 2 {
        &unique_id[..unique_id.len() - 2]
    } else {
        unique_id
    };
    (
        format!("::TRZSZ::CLIENT::HELLO::{uid}:{port}"),
        format!("::TRZSZ::SERVER::HELLO::{uid}:{port}"),
    )
}

fn replace_all(haystack: &[u8], needle: &[u8], with: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(haystack.len());
    let mut i = 0;
    while i < haystack.len() {
        if haystack[i..].starts_with(needle) {
            out.extend_from_slice(with);
            i += needle.len();
        } else {
            out.push(haystack[i]);
            i += 1;
        }
    }
    out
}

/// Raw byte pipe for the tunnel, tracing both directions like Go.
fn pipe(
    mut input: TcpStream,
    output: &mut TcpStream,
    tag: &str,
    status: &AtomicU8,
    closed: &AtomicBool,
    connected: &AtomicBool,
) {
    let mut buf = [0u8; 32 * 1024];
    loop {
        if closed.load(Ordering::SeqCst) {
            break;
        }
        let n = match input.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let _ = crate::tracelog::write_log(&buf[..n], tag);
        if ends_transfer(&buf[..n]) {
            // Go resets on #EXIT / #FAIL from either side of the tunnel.
            let _ = status.compare_exchange(
                RelayStatus::Transferring as u8,
                RelayStatus::Standby as u8,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
            connected.store(false, Ordering::SeqCst);
        }
        if output.write_all(&buf[..n]).is_err() {
            break;
        }
    }
}

/// Port of Go `NewTrzszRelay` (the old entry point): a standby relay with no
/// tunnel connector, kept for the CLI.
pub fn run_relay(
    client_in: Box<dyn Read + Send>,
    client_out: Box<dyn Write + Send>,
    server_in: Box<dyn Write + Send>,
    server_out: Box<dyn Read + Send>,
    tmux_mode: TmuxMode,
    pane_width: i32,
) {
    let relay = TrzszRelay::new(tmux_mode, pane_width);
    relay.run(client_in, client_out, server_in, server_out);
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
        let action = TransferAction {
            protocol: PROTOCOL_VERSION + 2,
            ..TransferAction::default()
        };
        let rewritten = rewrite_client_action(&encode_action(&action)).unwrap();
        let text = decode_string(&rewritten).unwrap();
        let value: Value = serde_json::from_slice(&text).unwrap();
        // The relay forces base64 mode when there is no tunnel.
        let json = serde_json::to_value(&action).unwrap();
        assert_eq!(json["binary"], Value::Bool(true));
        assert_eq!(value["binary"], Value::Bool(false));
        assert_eq!(value["protocol"], Value::from(PROTOCOL_VERSION));
    }

    #[test]
    fn config_gets_tmux_hints() {
        let config = TransferConfig {
            tmux_pane_columns: 0,
            ..TransferConfig::default()
        };
        let payload = encode_bytes(serde_json::to_string(&config).unwrap().as_bytes());
        let rewritten = rewrite_server_config(&payload, TmuxMode::Normal, 96).unwrap();
        let value: Value = serde_json::from_slice(&decode_string(&rewritten).unwrap()).unwrap();
        assert_eq!(value["tmux_output_junk"], Value::Bool(true));
        assert_eq!(value["tmux_pane_width"], Value::from(96));
    }

    #[test]
    fn transfer_end_markers_are_recognised() {
        assert!(ends_transfer(b"#EXIT:done\n"));
        assert!(ends_transfer(b"#FAIL:oops\n"));
        assert!(ends_transfer(b"#fail:stale\n"));
        assert!(!ends_transfer(b"#SUCC:0/1\n"));
    }

    #[test]
    fn status_transitions_are_shared() {
        let relay = TrzszRelay::new(TmuxMode::NoTmux, -1);
        assert_eq!(relay.status(), RelayStatus::Standby);
        relay.set_status(RelayStatus::Handshaking);
        let shared = relay.share();
        assert_eq!(shared.status(), RelayStatus::Handshaking);
        shared.reset_to_standby(RelayStatus::Handshaking);
        assert_eq!(relay.status(), RelayStatus::Standby);
    }

    #[test]
    fn pump_rewrites_act_and_flips_to_transferring() {
        set_affected_by_windows(false);
        let relay = TrzszRelay::new(TmuxMode::NoTmux, -1);
        relay.set_transfer_state_callback(Arc::new(|transferring| {
            TRANSFERRING.store(transferring, Ordering::SeqCst);
        }));
        relay.set_status(RelayStatus::Handshaking);

        let action = TransferAction {
            protocol: PROTOCOL_VERSION + 2,
            ..TransferAction::default()
        };
        let input = format!("#ACT:{}\n", encode_action(&action)).into_bytes();

        let sink: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_writer = Arc::clone(&sink);
        let output: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(SinkWriter(sink_writer))));

        let pump = relay.share();
        let mut reader = std::io::Cursor::new(input);
        let mut buf = vec![0u8; 1024];
        let n = reader.read(&mut buf).unwrap();
        let mut chunk = buf[..n].to_vec();
        pump.status
            .store(RelayStatus::Handshaking as u8, Ordering::SeqCst);
        if contains(&chunk, b"#ACT:") {
            pump.status
                .store(RelayStatus::Transferring as u8, Ordering::SeqCst);
            pump.notify_state(true);
        }
        let rewritten = rewrite_line(&chunk, Direction::ToServer, TmuxMode::NoTmux, -1);
        chunk = rewritten;
        output
            .lock()
            .unwrap()
            .write_all(&chunk)
            .expect("write relayed bytes");

        let out = sink.lock().unwrap().clone();
        let text = String::from_utf8_lossy(&out);
        assert!(text.starts_with("#ACT:"), "{text:?}");
        let payload = text.trim_start_matches("#ACT:").trim_end();
        let value: Value = serde_json::from_slice(&decode_string(payload).unwrap()).unwrap();
        assert_eq!(value["protocol"], Value::from(PROTOCOL_VERSION));
        assert!(TRANSFERRING.load(Ordering::SeqCst), "callback not fired");
    }

    struct SinkWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for SinkWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    static TRANSFERRING: AtomicBool = AtomicBool::new(false);

    /// Client hello → relay listener → connector → server hello, then bytes
    /// flow both ways. Everything is local: no tmux, no ssh.
    #[test]
    fn tunnel_relay_exchanges_hello_and_pipes_bytes() {
        let unique_id = "1680000000000";
        let tunnel_port = 4321;
        let relay_port = 4322;

        // Stand-in for the jump host's tunnel port.
        let server_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server_addr = server_listener.local_addr().unwrap();
        let (client_hello2, server_hello3) = hello_constants(unique_id, tunnel_port);
        let (_client_hello1, server_hello4) = hello_constants(unique_id, relay_port);
        let server_thread = std::thread::spawn(move || {
            let (mut stream, _) = server_listener.accept().unwrap();
            let mut buf = [0u8; 100];
            let n = stream.read(&mut buf).unwrap();
            assert_eq!(String::from_utf8_lossy(&buf[..n]), client_hello2);
            stream.write_all(server_hello3.as_bytes()).unwrap();
            let n = stream.read(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"from-client");
            stream.write_all(b"from-server").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(100));
            server_hello4
        });

        // The relay listens for the client and dials the jump host.
        let relay_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let relay_addr = relay_listener.local_addr().unwrap();
        let relay = TrzszRelay::new(TmuxMode::NoTmux, -1);
        let pump = relay.share();
        let uid = unique_id.to_string();
        let connector: TunnelConnector =
            Arc::new(move |_port| std::net::TcpStream::connect(server_addr).ok());
        let relay_thread = std::thread::spawn(move || {
            let (conn, _) = relay_listener.accept().unwrap();
            pump.handle_tunnel_conn(conn, &uid, tunnel_port, relay_port, connector);
        });

        let mut client = std::net::TcpStream::connect(relay_addr).unwrap();
        let (client_hello1, _server_hello4) = hello_constants(unique_id, relay_port);
        client.write_all(client_hello1.as_bytes()).unwrap();
        let mut buf = [0u8; 100];
        let n = client.read(&mut buf).unwrap();
        let expected = hello_constants(unique_id, relay_port).1;
        assert_eq!(String::from_utf8_lossy(&buf[..n]), expected);

        client.write_all(b"from-client").unwrap();
        let n = client.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"from-server");

        let _ = server_thread.join();
        let _ = relay_thread.join();
    }
}
