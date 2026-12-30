//! rustdesk/rustdesk-server#704: a websocket leg that stays idle must not be
//! closed by a fixed read deadline, while a leg that stops answering probes and
//! a connection that never upgrades still are. The timings are injected through
//! the environment, so the contract is checked in seconds.

mod common;

use hbb_common::{
    futures_util::stream::StreamExt,
    sleep,
    tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    },
    timeout,
};
use std::{
    net::SocketAddr,
    process::{Child, Command, Stdio},
};
use tempfile::TempDir;
use tungstenite::Message;

const PING_INTERVAL_MS: &str = "100";
const SILENCE_TIMEOUT_MS: &str = "400";
const HANDSHAKE_TIMEOUT_MS: &str = "400";

const UPGRADE_REQUEST: &str = "GET / HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";

/// A leg that sends no application data but answers the probes stays connected
/// for several silence windows.
async fn assert_idle_leg_stays_alive(ws_addr: SocketAddr) {
    let mut ws = common::ws_client(ws_addr).await;
    let mut pings = 0;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1_700);
    while std::time::Instant::now() < deadline {
        match timeout(500, ws.next()).await {
            Ok(Some(Ok(Message::Ping(_)))) => pings += 1,
            Ok(Some(Ok(Message::Pong(_)))) => {}
            Ok(other) => panic!("the idle websocket leg did not stay open: {other:?}"),
            Err(_) => {}
        }
    }
    assert!(pings > 0, "the server never probed the idle leg");
}

/// A leg that completes the upgrade and then stays silent is dropped.
async fn assert_silent_leg_is_dropped(ws_addr: SocketAddr) {
    let mut stream = TcpStream::connect(ws_addr).await.unwrap();
    stream.write_all(UPGRADE_REQUEST.as_bytes()).await.unwrap();
    let head = read_until_end_of_head(&mut stream).await;
    assert!(
        head.starts_with("HTTP/1.1 101"),
        "unexpected handshake reply: {head}"
    );
    assert!(
        read_until_closed(&mut stream, 3_000).await,
        "a websocket leg that never answered a probe was kept open"
    );
}

/// A connection that never upgrades is closed by the handshake deadline.
async fn assert_connection_without_upgrade_is_closed(ws_addr: SocketAddr) {
    let mut stream = TcpStream::connect(ws_addr).await.unwrap();
    assert!(
        read_until_closed(&mut stream, 3_000).await,
        "a connection that never upgrades was kept open"
    );
}

/// A request that is not a websocket upgrade is refused instead of waited on.
async fn assert_invalid_upgrade_is_refused(ws_addr: SocketAddr) {
    let mut stream = TcpStream::connect(ws_addr).await.unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    assert!(
        read_until_closed(&mut stream, 3_000).await,
        "a request that is not a websocket upgrade was kept open"
    );
}

async fn read_until_end_of_head(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        let n = timeout(2_000, stream.read(&mut chunk))
            .await
            .expect("no handshake reply")
            .unwrap();
        assert!(n > 0, "the server closed before the upgrade");
        head.extend_from_slice(&chunk[..n]);
        if head.windows(4).any(|window| window == b"\r\n\r\n") {
            return String::from_utf8_lossy(&head).into_owned();
        }
    }
}

/// Reads until the peer closes; false when the deadline passes first.
async fn read_until_closed(stream: &mut TcpStream, timeout_ms: u64) -> bool {
    timeout(timeout_ms, async {
        let mut buf = [0u8; 512];
        loop {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => return true,
                Ok(_) => {}
            }
        }
    })
    .await
    .is_ok()
}

struct Hbbs {
    child: Child,
    ws_addr: SocketAddr,
    _dir: TempDir,
}

impl Drop for Hbbs {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn start_hbbs() -> Hbbs {
    let port = common::reserve_ports();
    let dir = TempDir::new().unwrap();
    let log_path = dir.path().join("hbbs.log");
    let child = Command::new(env!("CARGO_BIN_EXE_hbbs"))
        .arg("-p")
        .arg(port.to_string())
        .env("DB_URL", dir.path().join("db_v2.sqlite3"))
        .env("TEST_HBBS", "no")
        .env("WS_PING_INTERVAL_MS", PING_INTERVAL_MS)
        .env("WS_SILENCE_TIMEOUT_MS", SILENCE_TIMEOUT_MS)
        .env("WS_HANDSHAKE_TIMEOUT_MS", HANDSHAKE_TIMEOUT_MS)
        .current_dir(dir.path())
        .stdout(Stdio::from(std::fs::File::create(&log_path).unwrap()))
        .stderr(Stdio::from(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&log_path)
                .unwrap(),
        ))
        .spawn()
        .unwrap();
    let ws_addr: SocketAddr = format!("127.0.0.1:{}", port + 2).parse().unwrap();
    let server = Hbbs {
        child,
        ws_addr,
        _dir: dir,
    };
    for _ in 0..50 {
        if TcpStream::connect(server.ws_addr).await.is_ok() {
            return server;
        }
        sleep(0.2).await;
    }
    panic!(
        "the hbbs websocket listener did not come up; log:\n{}",
        std::fs::read_to_string(&log_path).unwrap_or_default()
    );
}

async fn run_hbbr() {
    let mut relay = common::start_hbbr_env(&[
        ("WS_PING_INTERVAL_MS", PING_INTERVAL_MS),
        ("WS_SILENCE_TIMEOUT_MS", SILENCE_TIMEOUT_MS),
        ("WS_HANDSHAKE_TIMEOUT_MS", HANDSHAKE_TIMEOUT_MS),
    ])
    .await;
    assert_idle_leg_stays_alive(relay.ws_addr).await;
    assert_silent_leg_is_dropped(relay.ws_addr).await;
    assert_connection_without_upgrade_is_closed(relay.ws_addr).await;
    assert_invalid_upgrade_is_refused(relay.ws_addr).await;
    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died during the websocket liveness checks"
    );
}

async fn run_hbbs() {
    let mut server = start_hbbs().await;
    assert_idle_leg_stays_alive(server.ws_addr).await;
    assert_silent_leg_is_dropped(server.ws_addr).await;
    assert_connection_without_upgrade_is_closed(server.ws_addr).await;
    assert_invalid_upgrade_is_refused(server.ws_addr).await;
    assert!(
        server.child.try_wait().unwrap().is_none(),
        "hbbs died during the websocket liveness checks"
    );
}

#[test]
fn hbbr_keeps_an_idle_websocket_leg_alive() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run_hbbr());
}

#[test]
fn hbbs_keeps_an_idle_websocket_leg_alive() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run_hbbs());
}
