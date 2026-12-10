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

fn framed(bytes: &[u8] ) -> Vec<u8> {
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

/// The spawned relay also listens on port + 2 (websocket), so a whole free
/// neighborhood is reserved instead of a single port.
mod common;

/// hbbr serves the raw relay port for console commands when the peer is on
/// loopback, so a relay leg must arrive from a non-loopback source to reach the
/// pairing path. The listeners cover every interface, and this lookup only asks
/// the routing table for its source address — no packet is sent.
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

    // Readiness: the relay listener must accept before the test can drive the
    // pairing flow.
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

/// A relay session that is visible to the loopback console while it runs, and
/// that leaves the `sessions` view again once the legs close.
#[test]
fn sessions_console_reports_waiting_and_active_relay_sessions() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let mut relay = start_hbbr().await;
    let port = relay.addr.port();

    // A fresh relay lists no sessions, and the help lists the command. The
    // short form `s` proves the alias, and the help query proves the console
    // is responsive so an empty reply cannot be a silent failure.
    let fresh = console_query(port, "s").await;
    assert!(fresh.trim().is_empty(), "a fresh relay listed sessions: {fresh}");
    let help = console_query(port, "h").await;
    assert!(
        help.contains("sessions(s)"),
        "help does not list the sessions command: {help}"
    );

    // An unpaired leg parks in the `sessions` view with its source address.
    let mut ws = ws_client(relay.ws_addr).await;
    ws.send(tungstenite::Message::Binary(request_relay_msg("wave4-parked").into()))
        .await
        .unwrap();
    for _ in 0..20 {
        if console_query(port, "sessions")
            .await
            .contains("wave4-parked: waiting from")
        {
            break;
        }
        hbb_common::sleep(0.1).await;
    }
    let listed = console_query(port, "sessions").await;
    assert!(
        listed.contains("wave4-parked: waiting from"),
        "the parked leg is not listed: {listed}"
    );
    let ws_addr = ws
        .get_ref()
        .local_addr()
        .expect("websocket leg local address");
    assert!(
        listed.contains(&ws_addr.ip().to_string()),
        "the parked leg is listed without its source address: {listed}"
    );

    // Pair the tcp leg and prove the session forwards frames.
    let mut leg = TcpStream::connect(relay.addr).await.unwrap();
    leg.write_all(&framed(&request_relay_msg("wave4-parked")))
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

    // Push a larger payload and keep the session alive past a usage tick, so
    // the session line carries real traffic numbers.
    leg.write_all(&framed(&[0u8; 65536])).await.unwrap();
    let drained = timeout(5_000, ws.next())
        .await
        .expect("the relay never forwarded the payload")
        .expect("the relay dropped the session on a large frame")
        .unwrap();
    assert_eq!(drained.into_data().len(), 64 * 1024, "payload truncated");

    hbb_common::sleep(1.2).await;
    leg.write_all(&framed(&[0u8; 65536])).await.unwrap();
    let drained = timeout(5_000, ws.next())
        .await
        .expect("the relay never forwarded the second payload")
        .expect("the relay dropped the session on a large frame")
        .unwrap();
    assert_eq!(drained.into_data().len(), 64 * 1024, "payload truncated");

    // The paired session is listed with both leg addresses and traffic.
    let listed = console_query(port, "sessions").await;
    let line = listed
        .lines()
        .find(|l| l.contains("wave4-parked"))
        .expect("the paired session vanished from the sessions view");
    assert!(
        line.contains("<->"),
        "the session line lacks both endpoints: {line}"
    );
    let leg_addr = leg.local_addr().expect("tcp leg local address");
    assert!(
        line.contains(&leg_addr.ip().to_string()),
        "the session line lacks the tcp leg address: {line}"
    );
    assert!(
        line.contains(&ws_addr.ip().to_string()),
        "the session line lacks the websocket leg address: {line}"
    );
    assert!(
        !line.contains("waiting from"),
        "a paired session is still listed as waiting: {line}"
    );
    assert!(
        line.contains("MB") && line.contains("kb/s") && !line.contains("0.00MB"),
        "the session line carries no real traffic numbers: {line}"
    );

    // Closing the legs ends the session: it leaves the view again.
    drop(leg);
    drop(ws);
    for _ in 0..30 {
        if console_query(port, "sessions").await.trim().is_empty() {
            break;
        }
        hbb_common::sleep(0.1).await;
    }
    let listed = console_query(port, "s").await;
    assert!(
        listed.trim().is_empty(),
        "the session stayed listed after the legs closed: {listed}"
    );
    // The console must still be answering so the empty view is a real answer,
    // not a silent failure.
    let help = console_query(port, "h").await;
    assert!(
        help.contains("sessions(s)"),
        "console stopped answering after the session closed: {help}"
    );

    // A non-loopback peer cannot reach the console: its bytes take the relay
    // pairing path and no console output ever comes back.
    let mut outsider = TcpStream::connect(relay.addr).await.unwrap();
    outsider.write_all(b"sessions").await.unwrap();
    let mut leaked = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        match timeout(2_000, outsider.read(&mut chunk)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
            Ok(Ok(n)) => leaked.extend_from_slice(&chunk[..n]),
        }
    }
    assert!(
        leaked.is_empty(),
        "a non-loopback peer received console output: {}",
        String::from_utf8_lossy(&leaked)
    );

    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died during the sessions flow"
    );
}
