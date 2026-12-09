use hbb_common::{
    timeout,
    tokio::io::{AsyncReadExt, AsyncWriteExt},
    tokio::net::TcpStream,
};
use std::net::{IpAddr, SocketAddr};
use std::process::{Child, Command};
use tempfile::TempDir;

/// Kills hbbr before the temporary working directory goes away.
struct Relay {
    child: Child,
    addr: SocketAddr,
    _dir: TempDir,
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The spawned relay also listens on port + 2 (websocket), so a whole free
/// neighborhood is reserved instead of a single port.
mod common;

/// hbbr serves the raw relay port for console commands when the peer is on
/// loopback, so malformed relay input must arrive from a non-loopback source to
/// reach the frame decoder. The listeners cover every interface, and this
/// lookup only asks the routing table for its source address — no packet is
/// sent.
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
    let addr = SocketAddr::new(non_loopback_ipv4(), port);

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
    let mut relay = Relay {
        child,
        addr,
        _dir: dir,
    };

    // Readiness: hbbr accepts connections once it is listening.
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

/// rustdesk/rustdesk-server#712: malformed input on the relay port used to be
/// interpreted as a frame length header and crashed hbbr with
/// "memory allocation of ... bytes failed". The input must be dropped, and the
/// relay must stay healthy for the next client.
#[test]
fn malformed_input_on_the_relay_port_is_dropped_without_killing_hbbr() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let mut relay = start_hbbr().await;
    let mut buf = [0u8; 256];

    // The raw text input from the issue report.
    let mut conn = TcpStream::connect(relay.addr).await.unwrap();
    conn.write_all(b"stats\r\n").await.unwrap();
    let read = timeout(5_000, conn.read(&mut buf))
        .await
        .expect("hbbr kept the connection open for raw text input")
        .expect("read failed");
    assert_eq!(
        read, 0,
        "hbbr answered malformed input instead of dropping it"
    );
    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died on the #712 input"
    );

    // Same crash class: a frame header declaring ~1 GiB of payload.
    let mut conn = TcpStream::connect(relay.addr).await.unwrap();
    conn.write_all(&[0xffu8, 0xff, 0xff, 0xf8]).await.unwrap();
    let read = timeout(5_000, conn.read(&mut buf))
        .await
        .expect("hbbr kept the connection open for an oversized frame header")
        .expect("read failed");
    assert_eq!(
        read, 0,
        "hbbr answered an oversized header instead of dropping it"
    );
    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died on an oversized frame header"
    );

    // The relay stays healthy and accepts the next client.
    assert!(
        TcpStream::connect(relay.addr).await.is_ok(),
        "hbbr stopped accepting connections"
    );
}
