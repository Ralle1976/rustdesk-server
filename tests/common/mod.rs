//! Shared harness for the real-binary integration tests: a spawned `hbbr`, a
//! loopback console client and the relay-leg helpers.
#![allow(dead_code)]

use hbb_common::{
    bytes::{Bytes, BytesMut},
    bytes_codec::BytesCodec,
    futures_util::SinkExt,
    protobuf::Message,
    rendezvous_proto::{RendezvousMessage, RequestRelay},
    timeout,
    tokio::io::{AsyncReadExt, AsyncWriteExt},
    tokio::net::TcpStream,
    tokio_util::codec::Encoder,
};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::{Child, Command};
use tempfile::TempDir;

/// hbbs and hbbr derive extra listeners from their base port (port-1 for the NAT
/// test, port+2 for websocket), so a whole free neighborhood is reserved instead
/// of a single port.
///
/// The scan deliberately avoids the ephemeral range: Windows reserves large
/// blocks of it (WinNAT/Hyper-V) where a UDP bind is refused with EACCES even
/// though nothing is listening, so an ephemeral pick can be unusable.
///
/// Reservations are coordinated through a lock and a state file in the temp
/// directory, because the listeners set `SO_REUSEPORT` on Unix: two relays
/// would happily share a port and then answer the same console from different
/// processes.
pub fn reserve_ports() -> u16 {
    let temp = std::env::temp_dir();
    let _lock = PortLock::acquire(&temp.join("rustdesk-server-test-port-lock"));
    let state = temp.join("rustdesk-server-test-last-port");
    let last = std::fs::read_to_string(&state)
        .ok()
        .and_then(|value| value.trim().parse::<u16>().ok())
        .unwrap_or(21_100);
    // A neighborhood spans [port-1, port+2]; stepping by four keeps the next
    // reservation disjoint from the previous one.
    let start = if (21_100..=59_000).contains(&last) {
        last + 4
    } else {
        21_100
    };
    let port = (0..400)
        .map(|step| 21_100 + ((start - 21_100 + step * 4) % 38_000))
        .find(|candidate| neighborhood_is_free(*candidate))
        .unwrap_or_else(|| panic!("no free port neighborhood found"));
    let _ = std::fs::write(&state, port.to_string());
    port
}

/// Holds the cross-process reservation lock for one pick; a stale lock older
/// than two minutes is reclaimed so an aborted test run cannot wedge the suite.
struct PortLock {
    dir: Option<PathBuf>,
}

impl PortLock {
    fn acquire(dir: &std::path::Path) -> Self {
        for _ in 0..1_500 {
            match std::fs::create_dir(dir) {
                Ok(()) => return Self { dir: Some(dir.to_path_buf()) },
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(dir)
                        .and_then(|meta| meta.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .map(|age| age.as_secs() > 120)
                        .unwrap_or(false);
                    if stale {
                        let _ = std::fs::remove_dir(dir);
                        continue;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(_) => return Self { dir: None },
            }
        }
        // Proceeding without the lock only weakens the uniqueness guarantee; it
        // must not fail the test run.
        Self { dir: None }
    }
}

impl Drop for PortLock {
    fn drop(&mut self) {
        if let Some(dir) = &self.dir {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

fn neighborhood_is_free(port: u16) -> bool {
    let Some(top) = port.checked_add(2) else {
        return false;
    };
    // The default server, metrics and health ports stay out of every
    // reservation: a server started on its own defaults inside a
    // neighborhood collides with its default metrics or health listener
    // (hbbr on 21120 and 21122, hbbs on 21121 and 21123).
    if (port - 1..=top).any(|p| (21_115..=21_123).contains(&p)) {
        return false;
    }
    ((port - 1)..=top).all(|p| std::net::TcpListener::bind(("127.0.0.1", p)).is_ok())
        && std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok()
}

/// A free loopback TCP port for the metrics listener.
pub fn free_loopback_port() -> u16 {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("no loopback port");
    listener.local_addr().expect("local address").port()
}

/// Kills hbbr before the temporary working directory goes away.
pub struct Relay {
    pub child: Child,
    pub addr: SocketAddr,
    pub ws_addr: SocketAddr,
    pub log_path: PathBuf,
    _dir: TempDir,
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The relay port serves the loopback console, so relay legs must arrive from a
/// non-loopback source. This lookup only asks the routing table for its local
/// address; no packet is sent.
pub fn non_loopback_ipv4() -> IpAddr {
    let socket = std::net::UdpSocket::bind(("0.0.0.0", 0))
        .expect("no ipv4 networking in the test environment");
    socket
        .connect(("192.0.2.1", 80))
        .expect("no non-loopback route in the test environment");
    socket.local_addr().expect("local address").ip()
}

pub async fn start_hbbr_env(envs: &[(&str, &str)]) -> Relay {
    for attempt in 0..3 {
        if let Some(relay) = try_start_hbbr_env(envs).await {
            return relay;
        }
        if attempt < 2 {
            hbb_common::sleep(0.2).await;
        }
    }
    panic!("hbbr could not start on a free port neighborhood");
}

async fn try_start_hbbr_env(envs: &[(&str, &str)]) -> Option<Relay> {
    let port = reserve_ports();
    let ip = non_loopback_ipv4();

    let dir = TempDir::new().unwrap();
    let log_path = dir.path().join("hbbr.log");
    let mut command = Command::new(env!("CARGO_BIN_EXE_hbbr"));
    command.arg("-p").arg(port.to_string());
    for (name, value) in envs {
        command.env(name, value);
    }
    let child = command
        .current_dir(dir.path())
        .stdout(std::process::Stdio::from(
            std::fs::File::create(&log_path).unwrap(),
        ))
        .stderr(std::process::Stdio::from(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&log_path)
                .unwrap(),
        ))
        .spawn()
        .unwrap();
    let addr: SocketAddr = SocketAddr::new(ip, port);
    let ws_addr: SocketAddr = SocketAddr::new(ip, port + 2);
    let mut relay = Relay {
        child,
        addr,
        ws_addr,
        log_path,
        _dir: dir,
    };

    for _ in 0..50 {
        if let Ok(Some(status)) = relay.child.try_wait() {
            let log = std::fs::read_to_string(&relay.log_path).unwrap_or_default();
            eprintln!("hbbr exited during startup with {status}; retrying another port:\n{log}");
            return None;
        }
        if TcpStream::connect(relay.addr).await.is_ok() {
            // A port neighbor may hold the listener; give this child a moment
            // to surface its own bind error before claiming the port.
            hbb_common::sleep(0.05).await;
            if relay.child.try_wait().ok().flatten().is_none() {
                return Some(relay);
            }
            return None;
        }
        hbb_common::sleep(0.2).await;
    }
    let log = std::fs::read_to_string(&relay.log_path).unwrap_or_default();
    eprintln!("hbbr did not start listening within 10s; retrying another port:\n{log}");
    None
}

/// Queries the loopback console; returns the relay's reply, or an empty string
/// when the server does not answer within its own 1s read deadline yet.
pub async fn console_query(port: u16, cmd: &str) -> String {
    let console = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let Ok(mut stream) = TcpStream::connect(console).await else {
        return String::new();
    };
    if stream.write_all(cmd.as_bytes()).await.is_err() {
        return String::new();
    }
    read_available(&mut stream, 2_000).await
}

/// Polls the console until the reply contains `needle`, returning the reply.
pub async fn wait_for_console(port: u16, cmd: &str, needle: &str) -> String {
    let mut last = String::new();
    for _ in 0..50 {
        last = console_query(port, cmd).await;
        if last.contains(needle) {
            return last;
        }
        hbb_common::sleep(0.1).await;
    }
    last
}

/// Polls the console until the reply no longer contains `needle`.
pub async fn wait_for_console_gone(port: u16, cmd: &str, needle: &str) -> String {
    let mut last = String::new();
    for _ in 0..50 {
        last = console_query(port, cmd).await;
        if !last.contains(needle) {
            return last;
        }
        hbb_common::sleep(0.1).await;
    }
    last
}

/// Reads until the peer closes (or the deadline passes) so socket denial and
/// HTTP `Connection: close` are observable.
pub async fn read_available(stream: &mut TcpStream, timeout_ms: u64) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match timeout(timeout_ms, stream.read(&mut chunk)).await {
            Ok(Ok(0)) | Err(_) => break,
            Ok(Ok(n)) => buf.extend_from_slice(&chunk[..n]),
            Ok(Err(_)) => break,
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// True once the peer closed the stream (EOF or reset) within the deadline;
/// false while the peer keeps it open or still sends.
pub async fn closed_by_peer(stream: &mut TcpStream, timeout_ms: u64) -> bool {
    let mut chunk = [0u8; 1024];
    matches!(
        timeout(timeout_ms, stream.read(&mut chunk)).await,
        Ok(Ok(0)) | Ok(Err(_))
    )
}

pub fn request_relay_msg(uuid: &str, id: &str) -> Vec<u8> {
    let mut msg = RendezvousMessage::new();
    msg.set_request_relay(RequestRelay {
        id: id.to_owned(),
        uuid: uuid.to_owned(),
        ..Default::default()
    });
    msg.write_to_bytes().unwrap()
}

pub fn framed(bytes: &[u8]) -> Vec<u8> {
    let mut frame = BytesMut::new();
    BytesCodec::new()
        .encode(Bytes::from(bytes.to_vec()), &mut frame)
        .unwrap();
    frame.to_vec()
}

pub async fn ws_client(addr: SocketAddr) -> tokio_tungstenite::WebSocketStream<TcpStream> {
    let stream = TcpStream::connect(addr).await.unwrap();
    tokio_tungstenite::client_async(format!("ws://{addr}"), stream)
        .await
        .unwrap()
        .0
}

/// Parks a websocket leg under `uuid` and waits until the console lists it.
pub async fn park_leg(
    relay: &Relay,
    uuid: &str,
    id: &str,
) -> tokio_tungstenite::WebSocketStream<TcpStream> {
    let ws = ws_leg(relay, uuid, id).await;
    wait_for_console(
        relay.addr.port(),
        "sessions",
        &format!("{uuid}: waiting from"),
    )
    .await;
    ws
}

/// Sends the pairing relay request on the websocket port and returns without
/// waiting for the console: for a leg the relay is expected to refuse.
pub async fn ws_leg(
    relay: &Relay,
    uuid: &str,
    id: &str,
) -> tokio_tungstenite::WebSocketStream<TcpStream> {
    let mut ws = ws_client(relay.ws_addr).await;
    ws.send(tungstenite::Message::Binary(
        request_relay_msg(uuid, id).into(),
    ))
    .await
    .unwrap();
    ws
}

/// Sends the pairing relay request on the raw relay port.
pub async fn tcp_leg(relay: &Relay, uuid: &str, id: &str) -> TcpStream {
    let mut leg = TcpStream::connect(relay.addr).await.unwrap();
    leg.write_all(&framed(&request_relay_msg(uuid, id)))
        .await
        .unwrap();
    leg
}

/// Pairs a websocket leg and a tcp leg under one pair id and waits until the
/// session is listed as active.
pub async fn pair(
    relay: &Relay,
    uuid: &str,
    ws_id: &str,
    tcp_id: &str,
) -> (tokio_tungstenite::WebSocketStream<TcpStream>, TcpStream) {
    let ws = park_leg(relay, uuid, ws_id).await;
    let tcp = tcp_leg(relay, uuid, tcp_id).await;
    for _ in 0..50 {
        let out = console_query(relay.addr.port(), "sessions").await;
        if let Some(line) = out.lines().find(|line| line.starts_with(&format!("{uuid}: "))) {
            if !line.contains("waiting from") {
                return (ws, tcp);
            }
        }
        hbb_common::sleep(0.1).await;
    }
    panic!("pair {uuid} did not become active");
}

/// Sends one raw HTTP request to the metrics listener and returns the complete
/// response (headers and body).
pub async fn http_get(port: u16, request: &str) -> String {
    let Ok(mut stream) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await else {
        return String::new();
    };
    if stream.write_all(request.as_bytes()).await.is_err() {
        return String::new();
    }
    read_available(&mut stream, 5_000).await
}

/// Scrapes `GET /metrics` and returns the exposition body without the headers.
pub async fn scrape_metrics(port: u16) -> String {
    let raw = http_get(
        port,
        "GET /metrics HTTP/1.1\r\nHost: local\r\nConnection: close\r\n\r\n",
    )
    .await;
    raw.split("\r\n\r\n")
        .nth(1)
        .unwrap_or_default()
        .to_owned()
}

/// Waits until the metrics listener answers with `200 OK`.
pub async fn wait_for_metrics(port: u16) -> String {
    let mut last = String::new();
    for _ in 0..50 {
        last = http_get(port, "GET /metrics HTTP/1.1\r\nHost: local\r\n\r\n").await;
        if last.starts_with("HTTP/1.1 200 OK\r\n") {
            return last;
        }
        hbb_common::sleep(0.1).await;
    }
    panic!("metrics listener did not answer 200 within 5s; last response:\n{last}");
}

/// Extracts a sample value (`<name> <value>`) from an exposition body.
pub fn metric_value(body: &str, name: &str) -> Option<u64> {
    body.lines()
        .find_map(|line| line.strip_prefix(&format!("{name} ")))
        .and_then(|value| value.trim().parse().ok())
}
