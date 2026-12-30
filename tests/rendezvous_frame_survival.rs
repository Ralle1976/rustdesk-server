mod common;

use hbb_common::{
    bytes_codec::BytesCodec,
    futures_util::stream::StreamExt,
    protobuf::Message,
    rendezvous_proto::{rendezvous_message, RegisterPeer, RendezvousMessage, TestNatRequest},
    timeout,
    tokio::io::{AsyncReadExt, AsyncWriteExt},
    tokio::net::{TcpStream, UdpSocket},
    tokio_util::codec::Framed,
};
use std::net::SocketAddr;
use std::process::{Child, Command};
use tempfile::TempDir;

struct Server {
    child: Child,
    port: u16,
    addr: SocketAddr,
    nat_addr: SocketAddr,
    _dir: TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn isolated_command(program: &str) -> Command {
    let mut command = Command::new(program);
    for name in ["DB_URL", "RELAY_SERVERS", "ALWAYS_USE_RELAY", "TEST_HBBS", "MAX_MESSAGE_KB"] {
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

fn register_peer_msg(id: &str) -> Vec<u8> {
    let mut msg = RendezvousMessage::new();
    msg.set_register_peer(RegisterPeer {
        id: id.to_owned(),
        ..Default::default()
    });
    msg.write_to_bytes().unwrap()
}

async fn start_hbbs() -> Server {
    let mut last_log = String::new();
    for _ in 0..3 {
        let port = common::reserve_ports();
        let ip = common::non_loopback_ipv4();
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("db_v2.sqlite3");
        let log_path = dir.path().join("hbbs.log");
        let child = isolated_command(env!("CARGO_BIN_EXE_hbbs"))
            .arg("-p")
            .arg(port.to_string())
            .env("DB_URL", &db_path)
            .env("TEST_HBBS", "no")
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
        let mut server = Server {
            child,
            port,
            addr: SocketAddr::new(ip, port),
            nat_addr: SocketAddr::new(ip, port - 1),
            _dir: dir,
        };
        if wait_until_ready(&mut server).await {
            return server;
        }
        last_log = std::fs::read_to_string(&log_path).unwrap_or_default();
    }
    panic!("hbbs did not start within three attempts; last startup log:\n{last_log}");
}

async fn wait_until_ready(server: &mut Server) -> bool {
    let Ok(socket) = UdpSocket::bind("127.0.0.1:0").await else {
        return false;
    };
    let udp_addr: SocketAddr = format!("127.0.0.1:{}", server.port).parse().unwrap();
    let probe = register_peer_msg("frame-survival-readiness");
    for _ in 0..40 {
        if let Ok(Some(_)) = server.child.try_wait() {
            return false;
        }
        let mut buf = [0u8; 1024];
        let udp_ok = socket.send_to(&probe, udp_addr).await.is_ok()
            && matches!(timeout(500, socket.recv_from(&mut buf)).await, Ok(Ok(_)));
        if udp_ok
            && TcpStream::connect(server.addr).await.is_ok()
            && TcpStream::connect(server.nat_addr).await.is_ok()
        {
            return true;
        }
        hbb_common::sleep(0.1).await;
    }
    false
}

async fn assert_probe_dropped(
    server: &mut Server,
    target: SocketAddr,
    payload: &[u8],
    shutdown_write: bool,
    label: &str,
) {
    let mut buf = [0u8; 256];
    let mut conn = TcpStream::connect(target).await.unwrap();
    conn.write_all(payload).await.unwrap();
    if shutdown_write {
        conn.shutdown().await.unwrap();
    }
    let read = timeout(5_000, conn.read(&mut buf))
        .await
        .unwrap_or_else(|_| panic!("hbbs kept {target} open for {label}"))
        .expect("read failed");
    assert_eq!(read, 0, "hbbs answered {label} on {target} instead of dropping it");
    assert!(
        server.child.try_wait().unwrap().is_none(),
        "hbbs died on {label} at {target}"
    );
}

async fn assert_valid_nat_test(target: SocketAddr) {
    let mut msg = RendezvousMessage::new();
    msg.set_test_nat_request(TestNatRequest {
        serial: 1,
        ..Default::default()
    });
    let mut conn = TcpStream::connect(target).await.unwrap();
    let local_port = conn.local_addr().unwrap().port() as i32;
    conn.write_all(&common::framed(&msg.write_to_bytes().unwrap()))
        .await
        .unwrap();

    let mut framed = Framed::new(conn, BytesCodec::new());
    let reply = timeout(5_000, framed.next())
        .await
        .unwrap_or_else(|_| panic!("hbbs did not answer TestNatRequest on {target}"))
        .expect("hbbs closed before answering TestNatRequest")
        .expect("invalid response frame");
    let parsed = RendezvousMessage::parse_from_bytes(&reply).unwrap();
    match parsed.union {
        Some(rendezvous_message::Union::TestNatResponse(res)) => {
            assert_eq!(res.port, local_port);
        }
        other => panic!("unexpected response on {target}: {other:?}"),
    }
}

/// rustdesk/rustdesk-server#712: oversized frame headers or plaintext probes
/// on hbbs NAT test (PORT-1 / 21115) and rendezvous TCP (PORT / 21116) must be
/// rejected without OOM/crash while valid frames keep working.
#[test]
fn malformed_input_on_hbbs_tcp_listeners_is_dropped_without_killing_hbbs() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let mut server = start_hbbs().await;
    let issue_712_header = ((0x3FC7_1C74usize << 2) as u32 | 0x3).to_le_bytes();

    for target in [server.nat_addr, server.addr] {
        assert_probe_dropped(&mut server, target, &issue_712_header, false, "0x3FC71C74 header").await;
        assert_probe_dropped(&mut server, target, b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n", false, "HTTP GET").await;
        assert_probe_dropped(&mut server, target, b"\xff\xfb\x1f\xff\xfd\x18\r\n", false, "telnet IAC banner").await;
        assert_probe_dropped(&mut server, target, b"HEAD / HTTP/1.1\r\n\r\n", false, "short garbage frame").await;
        assert_probe_dropped(&mut server, target, b"\x03\x00", true, "truncated frame header").await;
        assert_valid_nat_test(target).await;
    }

    assert!(
        server.child.try_wait().unwrap().is_none(),
        "hbbs died after handling valid frames"
    );
}
