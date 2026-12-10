use hbb_common::{
    bytes::{Bytes, BytesMut},
    bytes_codec::BytesCodec,
    futures_util::{sink::SinkExt, stream::StreamExt},
    protobuf::Message,
    rendezvous_proto::{RendezvousMessage, RequestRelay},
    timeout,
    tokio::io::{AsyncReadExt, AsyncWriteExt},
    tokio::net::TcpStream,
    tokio_util::codec::Encoder,
};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::{Child, Command};
use tempfile::TempDir;

/// Kills hbbr before the temporary working directory goes away.
struct Relay {
    child: Child,
    addr: SocketAddr,
    ws_addr: SocketAddr,
    _dir: TempDir,
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn request_relay_msg(uuid: &str) -> Vec<u8> {
    let mut msg = RendezvousMessage::new();
    msg.set_request_relay(RequestRelay {
        id: format!("{uuid}-id"),
        uuid: uuid.to_owned(),
        ..Default::default()
    });
    msg.write_to_bytes().unwrap()
}

fn framed(bytes: &[u8]) -> Vec<u8> {
    let mut frame = BytesMut::new();
    BytesCodec::new()
        .encode(Bytes::from(bytes.to_vec()), &mut frame)
        .unwrap();
    frame.to_vec()
}

async fn ws_client(addr: SocketAddr) -> tokio_tungstenite::WebSocketStream<TcpStream> {
    let stream = TcpStream::connect(addr).await.unwrap();
    tokio_tungstenite::client_async(format!("ws://{addr}"), stream)
        .await
        .unwrap()
        .0
}

mod common;

/// The relay port serves the loopback console, so relay legs must arrive from a
/// non-loopback source. This lookup only asks the routing table for its local
/// address; no packet is sent.
fn non_loopback_ipv4() -> IpAddr {
    let socket = std::net::UdpSocket::bind(("0.0.0.0", 0))
        .expect("no ipv4 networking in the test environment");
    socket
        .connect(("192.0.2.1", 80))
        .expect("no non-loopback route in the test environment");
    socket.local_addr().expect("local address").ip()
}

async fn start_hbbr() -> Relay {
    let port = common::reserve_ports();
    let ip = non_loopback_ipv4();

    let dir = TempDir::new().unwrap();
    let log_path = dir.path().join("hbbr.log");
    let child = Command::new(env!("CARGO_BIN_EXE_hbbr"))
        .arg("-p")
        .arg(port.to_string())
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
        _dir: dir,
    };

    for _ in 0..50 {
        if TcpStream::connect(relay.addr).await.is_ok() {
            return relay;
        }
        if let Ok(Some(status)) = relay.child.try_wait() {
            let log = std::fs::read_to_string(&log_path).unwrap_or_default();
            panic!("hbbr exited during startup with {status}; last startup log:\n{log}");
        }
        hbb_common::sleep(0.2).await;
    }
    let log = std::fs::read_to_string(&log_path).unwrap_or_default();
    panic!("hbbr did not start listening within 10s; last startup log:\n{log}");
}

/// Queries the loopback console; returns the relay's reply, or an empty string
/// when the server does not answer within its own 1s read deadline yet.
async fn console_query(port: u16, cmd: &str) -> String {
    let console = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let Ok(mut stream) = TcpStream::connect(console).await else {
        return String::new();
    };
    if stream.write_all(cmd.as_bytes()).await.is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match timeout(2_000, stream.read(&mut chunk)).await {
            Ok(Ok(0)) | Err(_) => break,
            Ok(Ok(n)) => buf.extend_from_slice(&chunk[..n]),
            Ok(Err(_)) => break,
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// `kill <uuid>` closes a waiting leg and a paired session from the loopback
/// console without restarting the relay.
#[test]
fn kill_console_closes_waiting_and_active_relay_sessions() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let mut relay = start_hbbr().await;
    let port = relay.addr.port();

    // An unknown pair id is reported as not found instead of pretending to act.
    assert_eq!(
        console_query(port, "kill wave5-absent").await,
        "false\n",
        "kill of an unknown pair id must report false"
    );

    // A waiting leg leaves the view and the socket closes when killed.
    let mut ws = ws_client(relay.ws_addr).await;
    ws.send(tungstenite::Message::Binary(
        request_relay_msg("wave5-kill-waiting").into(),
    ))
    .await
    .unwrap();
    for _ in 0..20 {
        if console_query(port, "sessions")
            .await
            .contains("wave5-kill-waiting: waiting from")
        {
            break;
        }
        hbb_common::sleep(0.1).await;
    }
    let listed = console_query(port, "sessions").await;
    assert!(
        listed.contains("wave5-kill-waiting: waiting from"),
        "the parked leg is not listed before the kill: {listed}"
    );
    assert_eq!(
        console_query(port, "kill wave5-kill-waiting").await,
        "true\n",
        "kill of a waiting leg must report true"
    );
    let closed = timeout(2_000, ws.next())
        .await
        .expect("the killed waiting leg was not closed within 2s");
    assert!(
        matches!(closed, None | Some(Err(_))),
        "the killed waiting leg still received data"
    );
    let listed = console_query(port, "sessions").await;
    assert!(
        !listed.contains("wave5-kill-waiting"),
        "the killed waiting leg stayed listed: {listed}"
    );

    // A paired session forwards traffic, then the kill ends it on both legs.
    let mut ws = ws_client(relay.ws_addr).await;
    ws.send(tungstenite::Message::Binary(
        request_relay_msg("wave5-kill-active").into(),
    ))
    .await
    .unwrap();
    let mut leg = TcpStream::connect(relay.addr).await.unwrap();
    leg.write_all(&framed(&request_relay_msg("wave5-kill-active")))
        .await
        .unwrap();
    leg.write_all(&framed(&[7u8; 6])).await.unwrap();
    let got = timeout(5_000, ws.next())
        .await
        .expect("the relay never forwarded the probe frame after pairing")
        .expect("the relay closed the session before any data was relayed")
        .unwrap();
    assert_eq!(
        got.into_data(),
        vec![7u8; 6],
        "the relay forwarded a corrupted probe frame"
    );
    let listed = console_query(port, "sessions").await;
    assert!(
        listed.contains("wave5-kill-active: ") && listed.contains("<->"),
        "the paired session is not listed before the kill: {listed}"
    );

    assert_eq!(
        console_query(port, "kill wave5-kill-active").await,
        "true\n",
        "kill of an active session must report true"
    );
    let closed = timeout(2_000, ws.next())
        .await
        .expect("the killed websocket leg was not closed within 2s");
    assert!(
        matches!(closed, None | Some(Err(_))),
        "the killed websocket leg still received data"
    );
    let mut chunk = [0u8; 64];
    let eof = timeout(2_000, leg.read(&mut chunk))
        .await
        .expect("the killed tcp leg was not closed within 2s");
    assert!(
        matches!(eof, Ok(0) | Err(_)),
        "the killed tcp leg still received data: {eof:?}"
    );
    for _ in 0..30 {
        if console_query(port, "sessions").await.trim().is_empty() {
            break;
        }
        hbb_common::sleep(0.1).await;
    }
    let listed = console_query(port, "s").await;
    assert!(
        !listed.contains("wave5-kill-active"),
        "the killed session stayed listed: {listed}"
    );
    // The console must still answer after the kills, so the empty view is real.
    let help = console_query(port, "h").await;
    assert!(
        help.contains("kill(k) <uuid>"),
        "the console stopped answering or the help lacks kill: {help}"
    );

    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died during the kill flow"
    );
}
