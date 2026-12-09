use hbb_common::{
    bytes::{Bytes, BytesMut},
    bytes_codec::BytesCodec,
    protobuf::Message,
    rendezvous_proto::{
        register_pk_response, rendezvous_message, NatType, PunchHoleRequest, RegisterPeer,
        RegisterPk, RendezvousMessage,
    },
    timeout,
    tokio::io::{AsyncReadExt, AsyncWriteExt},
    tokio::net::{TcpStream, UdpSocket},
    tokio_util::codec::Encoder,
};
use std::{
    net::SocketAddr,
    process::{Child, Command},
};
use tempfile::TempDir;

const PEER_ID: &str = "testpeer42";
/// A punch-hole request must carry the configured server key; this value is not
/// valid base64, so hbbs keeps it verbatim instead of treating it as a private
/// key and deriving a public key from it.
const SERVER_KEY: &str = "testkey123";

/// Kills hbbs before the temporary working directory goes away.
struct Server {
    child: Child,
    port: u16,
    addr: SocketAddr,
    _dir: TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Environment settings that change which path a punch-hole request takes or
/// the start-up self-check must not leak in from the caller's shell; the test
/// sets its own values explicitly.
fn isolated_command(program: &str) -> Command {
    let mut command = Command::new(program);
    for name in ["DB_URL", "RELAY_SERVERS", "ALWAYS_USE_RELAY", "TEST_HBBS"] {
        for (key, _) in std::env::vars_os() {
            if key
                .to_str()
                .map(|key| key.to_uppercase().replace('_', "-") == name.replace('_', "-"))
                .unwrap_or(false)
            {
                command.env_remove(key);
            }
        }
    }
    command
}

mod common;

async fn start_hbbs() -> Server {
    // A port can be taken between the reservation and the child binding it, so
    // a child that dies during startup is retried with a fresh neighborhood.
    let mut last_log = String::new();
    for _ in 0..3 {
        let port = common::reserve_ports();
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("db_v2.sqlite3");
        let log_path = dir.path().join("hbbs.log");
        let child = isolated_command(env!("CARGO_BIN_EXE_hbbs"))
            .arg("-p")
            .arg(port.to_string())
            .arg("-k")
            .arg(SERVER_KEY)
            .env("DB_URL", &db_path)
            .env("ALWAYS_USE_RELAY", "Y")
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
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let mut server = Server {
            child,
            port,
            addr,
            _dir: dir,
        };
        if wait_until_ready(&mut server).await {
            return server;
        }
        last_log = std::fs::read_to_string(&log_path).unwrap_or_default();
    }
    panic!("hbbs did not start within three attempts; last startup log:\n{last_log}");
}

/// Readiness: the TCP punch-hole listener accepts and the UDP service answers
/// a register_peer probe.
async fn wait_until_ready(server: &mut Server) -> bool {
    let probe = match UdpSocket::bind("127.0.0.1:0").await {
        Ok(socket) => socket,
        Err(_) => return false,
    };
    let probe_msg = register_peer_msg("readiness-probe");
    for _ in 0..40 {
        if let Ok(Some(_)) = server.child.try_wait() {
            return false;
        }
        if TcpStream::connect(("127.0.0.1", server.port)).await.is_ok()
            && udp_answers_register_peer(&probe, server.addr, &probe_msg).await
        {
            return true;
        }
        hbb_common::sleep(0.1).await;
    }
    false
}

async fn udp_answers_register_peer(socket: &UdpSocket, addr: SocketAddr, msg: &[u8]) -> bool {
    if socket.send_to(msg, addr).await.is_err() {
        return false;
    }
    let mut buf = [0u8; 1024];
    match timeout(500, socket.recv_from(&mut buf)).await {
        Ok(Ok((n, _))) => matches!(
            RendezvousMessage::parse_from_bytes(&buf[..n]).map(|parsed| parsed.union),
            Ok(Some(rendezvous_message::Union::RegisterPeerResponse(_)))
        ),
        _ => false,
    }
}

fn register_peer_msg(id: &str) -> Vec<u8> {
    let mut msg = RendezvousMessage::new();
    msg.set_register_peer(RegisterPeer {
        id: id.to_owned(),
        ..Default::default()
    });
    msg.write_to_bytes().unwrap()
}

fn register_pk_msg(id: &str) -> Vec<u8> {
    let mut msg = RendezvousMessage::new();
    msg.set_register_pk(RegisterPk {
        id: id.to_owned(),
        uuid: vec![7u8; 16].into(),
        pk: vec![9u8; 32].into(),
        ..Default::default()
    });
    msg.write_to_bytes().unwrap()
}

/// Registers the peer and returns hbbs' storage result.
async fn register_peer(
    socket: &UdpSocket,
    addr: SocketAddr,
    id: &str,
) -> register_pk_response::Result {
    socket.send_to(&register_pk_msg(id), addr).await.unwrap();
    for _ in 0..5 {
        let mut buf = [0u8; 4096];
        let (n, _) = timeout(2_000, socket.recv_from(&mut buf))
            .await
            .expect("hbbs did not answer register_pk within 2s")
            .expect("udp recv failed");
        if let Ok(parsed) = RendezvousMessage::parse_from_bytes(&buf[..n]) {
            if let Some(rendezvous_message::Union::RegisterPkResponse(r)) = parsed.union {
                return r
                    .result
                    .enum_value()
                    .expect("hbbs replied with an unknown register_pk result");
            }
        }
    }
    panic!("hbbs never answered register_pk");
}

fn framed(bytes: &[u8]) -> Vec<u8> {
    let mut frame = BytesMut::new();
    BytesCodec::new()
        .encode(Bytes::from(bytes.to_vec()), &mut frame)
        .unwrap();
    frame.to_vec()
}

/// Sends a punch-hole request over the supported TCP path. The returned stream
/// must stay alive while hbbs forwards the request to the target peer.
async fn send_punch_hole_request(port: u16, id: &str) -> TcpStream {
    let mut msg = RendezvousMessage::new();
    msg.set_punch_hole_request(PunchHoleRequest {
        id: id.to_owned(),
        licence_key: SERVER_KEY.to_owned(),
        ..Default::default()
    });
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream
        .write_all(&framed(&msg.write_to_bytes().unwrap()))
        .await
        .unwrap();
    stream
}

/// How hbbs routed the last punch-hole request, as seen by the target peer.
enum Route {
    /// `FetchLocalAddr`: the peers were told to exchange local addresses.
    LocalShortcut,
    /// `PunchHole` with the forced-relay NAT type.
    ForcedRelay,
    /// Any other punch-hole forwarding.
    Other,
}

/// Picks the forwarded punch-hole message out of unrelated datagrams such as
/// configure_update replies.
async fn recv_route(socket: &UdpSocket) -> Route {
    for _ in 0..10 {
        let mut buf = [0u8; 4096];
        let (n, _) = timeout(5_000, socket.recv_from(&mut buf))
            .await
            .expect("hbbs never forwarded the punch-hole request within 5s")
            .expect("udp recv failed");
        let Ok(parsed) = RendezvousMessage::parse_from_bytes(&buf[..n]) else {
            continue;
        };
        match parsed.union {
            Some(rendezvous_message::Union::FetchLocalAddr(_)) => return Route::LocalShortcut,
            Some(rendezvous_message::Union::PunchHole(ph)) => {
                if ph.nat_type.enum_value() == Ok(NatType::SYMMETRIC) {
                    return Route::ForcedRelay;
                }
                return Route::Other;
            }
            _ => {}
        }
    }
    panic!("hbbs only sent unrelated datagrams");
}

async fn console(port: u16, command: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port - 1))
        .await
        .expect("console port not reachable");
    stream.write_all(command.as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    timeout(5_000, stream.read_to_end(&mut reply))
        .await
        .expect("console did not answer within 5s")
        .unwrap();
    String::from_utf8(reply).unwrap().trim().to_owned()
}

/// rustdesk/rustdesk-server#677: with ALWAYS_USE_RELAY the same-intranet
/// shortcut must not answer with FetchLocalAddr. Peers behind the same public
/// IP would otherwise connect directly and never reach the relay, even though
/// the operator asked for it. The runtime console toggle must work the same way
/// as the startup environment value.
#[test]
fn always_use_relay_routes_same_ip_peers_through_the_relay() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let mut server = start_hbbs().await;
    let port = server.port;

    // The target peer registers from the same loopback address the requester
    // uses below, which is exactly the same-public-IP case from the issue.
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let result = register_peer(&peer, server.addr, PEER_ID).await;
    assert_eq!(
        result,
        register_pk_response::Result::OK,
        "the target peer could not register"
    );

    // Startup value: no LAN shortcut, the request is forwarded as a punch hole
    // with the forced-relay NAT type.
    let _requester = send_punch_hole_request(port, PEER_ID).await;
    assert!(
        matches!(recv_route(&peer).await, Route::ForcedRelay),
        "ALWAYS_USE_RELAY did not disable the same-intranet local-address shortcut"
    );

    // Runtime off: the shortcut is used again for the same peers.
    let reply = console(port, "always-use-relay N").await;
    assert!(reply.contains("ALWAYS_USE_RELAY: false"), "{reply}");
    let _requester = send_punch_hole_request(port, PEER_ID).await;
    assert!(
        matches!(recv_route(&peer).await, Route::LocalShortcut),
        "disabling ALWAYS_USE_RELAY did not restore the local-address shortcut"
    );

    // Runtime on: forced relay applies immediately, without a restart.
    let reply = console(port, "always-use-relay Y").await;
    assert!(reply.contains("ALWAYS_USE_RELAY: true"), "{reply}");
    let _requester = send_punch_hole_request(port, PEER_ID).await;
    assert!(
        matches!(recv_route(&peer).await, Route::ForcedRelay),
        "the runtime toggle did not disable the local-address shortcut"
    );

    assert!(
        server.child.try_wait().unwrap().is_none(),
        "hbbs died while handling the punch-hole requests"
    );
}
