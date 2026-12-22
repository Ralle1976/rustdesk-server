use hbb_common::{
    timeout,
    tokio::io::{AsyncReadExt, AsyncWriteExt},
    tokio::net::TcpStream,
};

/// The spawned relay also listens on port + 2 (websocket), so a whole free
/// neighborhood is reserved instead of a single port.
mod common;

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

async fn assert_probe_dropped(
    relay: &mut common::Relay,
    payload: &[u8],
    shutdown_write: bool,
    label: &str,
) {
    let mut buf = [0u8; 256];
    let mut conn = TcpStream::connect(relay.addr).await.unwrap();
    conn.write_all(payload).await.unwrap();
    if shutdown_write {
        conn.shutdown().await.unwrap();
    }
    let read = timeout(5_000, conn.read(&mut buf))
        .await
        .unwrap_or_else(|_| panic!("hbbr kept the connection open for {label}"))
        .expect("read failed");
    assert_eq!(
        read, 0,
        "hbbr answered {label} instead of dropping it"
    );
    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died on {label}"
    );
}

async fn run() {
    let mut relay = common::start_hbbr_env(&[("METRICS_PORT", "0")]).await;

    // Exact #712 length prefix (0x3FC71C74 = 1_070_071_572 bytes) and raw probes.
    let issue_712_header = ((0x3FC7_1C74usize << 2) as u32 | 0x3).to_le_bytes();
    assert_probe_dropped(&mut relay, &issue_712_header, false, "0x3FC71C74 header").await;
    assert_probe_dropped(&mut relay, b"stats\r\n", false, "raw text input").await;
    assert_probe_dropped(&mut relay, &[0xffu8, 0xff, 0xff, 0xf8], false, "oversized frame header").await;
    assert_probe_dropped(&mut relay, b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n", false, "HTTP GET").await;
    assert_probe_dropped(&mut relay, b"\xff\xfb\x1f\xff\xfd\x18\r\n", false, "telnet IAC banner").await;
    assert_probe_dropped(&mut relay, b"HEAD / HTTP/1.1\r\n\r\n", false, "short garbage frame").await;
    assert_probe_dropped(&mut relay, b"\x03\x00", true, "truncated frame header").await;

    // The relay stays healthy and accepts a normal-sized valid RequestRelay frame.
    let mut leg = common::tcp_leg(&relay, "frame-survival-ok", "frame-survival-peer").await;
    let listed = common::wait_for_console(
        relay.addr.port(),
        "sessions",
        "frame-survival-ok: waiting from",
    )
    .await;
    assert!(
        listed.contains("frame-survival-ok: waiting from"),
        "hbbr did not accept valid relay request after probes: {listed}"
    );
    drop(leg.shutdown().await);
    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died after handling valid relay request"
    );
}
