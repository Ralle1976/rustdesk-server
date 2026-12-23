use super::*;
use std::time::{Duration, Instant};

const BODY: &str = "rustdesk_hbbs_register_peer_total 0\n";
const GET: &str = "GET /metrics HTTP/1.1\r\nHost: local\r\n\r\n";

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

async fn answer_in_background(
    server: TcpStream,
    read_timeout_ms: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        answer(server, || async { BODY.to_owned() }, read_timeout_ms).await;
    })
}

async fn exchange(client: &mut TcpStream, request: &str) -> String {
    client.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    client.read_to_end(&mut raw).await.unwrap();
    String::from_utf8(raw).unwrap()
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
fn only_get_metrics_is_served() {
    for (head, served) in [
        ("GET /metrics HTTP/1.1\r\nHost: local\r\n\r\n", true),
        ("GET /metrics\n\n", true),
        ("GET /metrics?x=1 HTTP/1.1\r\n\r\n", false),
        ("POST /metrics HTTP/1.1\r\n\r\n", false),
        ("GET / HTTP/1.1\r\n\r\n", false),
        ("GET /metricsx HTTP/1.1\r\n\r\n", false),
    ] {
        assert_eq!(metrics_request(head.as_bytes()), served, "{head:?}");
    }
}

#[test]
fn metrics_are_served_in_text_format_and_the_connection_closed() {
    runtime().block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (mut client, server) = pair(&listener).await;
        let answered = answer_in_background(server, METRICS_READ_TIMEOUT_MS).await;
        let raw = exchange(&mut client, GET).await;
        answered.await.unwrap();
        assert_eq!(
            raw,
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
                BODY.len()
            )
        );

        // Anything but GET /metrics is a 404 with an empty body.
        let (mut client, server) = pair(&listener).await;
        let answered = answer_in_background(server, METRICS_READ_TIMEOUT_MS).await;
        let raw = exchange(&mut client, "POST /metrics HTTP/1.1\r\n\r\n").await;
        answered.await.unwrap();
        assert_eq!(
            raw,
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    });
}

#[test]
fn silent_client_is_closed_by_the_read_deadline() {
    runtime().block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (mut client, server) = pair(&listener).await;
        let answered = answer_in_background(server, 200).await;
        let started = Instant::now();
        let mut raw = Vec::new();
        client.read_to_end(&mut raw).await.unwrap();
        answered.await.unwrap();
        assert!(raw.is_empty(), "a silent client received {raw:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
    });
}

#[test]
fn connections_beyond_the_cap_are_closed_at_once() {
    runtime().block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, || async { BODY.to_owned() }));
        // The cap is exhausted by silent clients, which hold their permit
        // until the read deadline passes. Connections are accepted in order,
        // so the excess one is the one closed.
        let mut held = Vec::new();
        for _ in 0..METRICS_MAX_CONNECTIONS {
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
