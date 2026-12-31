use super::*;
use hbb_common::{timeout, tokio::io::AsyncWriteExt};
use std::time::{Duration, Instant};

const BODY: &str = "rustdesk_hbbs_register_peer_total 0\n";

fn runtime() -> hbb_common::tokio::runtime::Runtime {
    hbb_common::tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// One accepted connection of a throwaway listener, client side first.
async fn pair(listener: &TcpListener) -> (TcpStream, TcpStream) {
    let client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (server, _) = listener.accept().await.unwrap();
    (client, server)
}

/// A responder for the transport tests: the surfaces have their own answer,
/// the transport only cares that a request is written back.
async fn answer(mut stream: TcpStream, read_timeout_ms: u64) {
    let Ok(Some(_head)) = timeout(read_timeout_ms, read_head(&mut stream)).await else {
        return;
    };
    let response = http_response(200, "text/plain; version=0.0.4", BODY);
    let _ = timeout(read_timeout_ms, stream.write_all(&response)).await;
    let _ = stream.shutdown().await;
}

#[test]
fn unset_and_invalid_knobs_resolve_to_the_documented_default() {
    let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    assert_eq!(parse_port("P", None, 21121), 21121);
    assert_eq!(parse_port("P", Some("0"), 21121), 0);
    assert_eq!(parse_port("P", Some("65535"), 21121), 65535);
    for invalid in ["65536", "-1", "abc", ""] {
        assert_eq!(parse_port("P", Some(invalid), 21121), 21121, "{invalid:?}");
    }
    assert_eq!(parse_ip("B", None, loopback), loopback);
    assert_eq!(
        parse_ip("B", Some("0.0.0.0"), loopback),
        "0.0.0.0".parse::<IpAddr>().unwrap()
    );
    assert_eq!(parse_ip("B", Some("loopback"), loopback), loopback);
}

#[test]
fn silent_client_is_closed_by_the_read_deadline() {
    runtime().block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (mut client, server) = pair(&listener).await;
        tokio::spawn(async move {
            answer(server, 200).await;
        });
        let started = Instant::now();
        let mut raw = Vec::new();
        client.read_to_end(&mut raw).await.unwrap();
        assert!(raw.is_empty(), "a silent client received {raw:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
    });
}

#[test]
fn connections_beyond_the_cap_are_closed_at_once() {
    runtime().block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, |stream| {
            Box::pin(answer(stream, READ_TIMEOUT_MS))
        }));
        // The cap is exhausted by silent clients, which hold their permit
        // until the read deadline passes. Connections are accepted in order,
        // so the excess one is the one closed.
        let mut held = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            held.push(TcpStream::connect(addr).await.unwrap());
        }
        let mut excess = TcpStream::connect(addr).await.unwrap();
        let started = Instant::now();
        let mut raw = Vec::new();
        excess.read_to_end(&mut raw).await.unwrap();
        assert!(raw.is_empty(), "an excess client received {raw:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
    });
}
