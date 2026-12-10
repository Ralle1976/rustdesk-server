//! Real-binary acceptance checks for the metrics endpoint: exposition format,
//! 404 discipline, loopback-only binding, counter accounting and listener
//! hardening.

use hbb_common::{
    futures_util::stream::StreamExt,
    timeout,
    tokio::io::{AsyncReadExt, AsyncWriteExt},
    tokio::net::TcpStream,
};
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

mod common;

#[test]
fn metrics_endpoint_serves_loopback_scrapes_and_counts_relay_traffic() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let metrics_port = common::free_loopback_port();
    let metrics_port_text = metrics_port.to_string();
    let mut relay = common::start_hbbr_env(&[
        ("METRICS_PORT", metrics_port_text.as_str()),
        ("HISTORY_CAPACITY", "4"),
    ])
    .await;
    let _port = relay.addr.port();

    let raw = common::wait_for_metrics(metrics_port).await;
    assert!(
        raw.contains("Content-Type: text/plain; version=0.0.4"),
        "wrong content type: {raw}"
    );
    assert!(
        raw.contains("Connection: close"),
        "the response must close the connection: {raw}"
    );
    let body = raw.split("\r\n\r\n").nth(1).unwrap_or_default().to_owned();
    assert!(body.ends_with('\n'), "the exposition must end with a final LF");
    for name in [
        "rustdesk_relay_sessions_active",
        "rustdesk_relay_sessions_waiting",
        "rustdesk_relay_sessions_total",
        "rustdesk_relay_sessions_denied_total",
        "rustdesk_relay_bytes_total",
        "rustdesk_relay_history_entries",
        "rustdesk_relay_drain_active",
        "rustdesk_build_info",
    ] {
        assert!(body.contains(&format!("# HELP {name}")), "missing HELP for {name}");
        assert!(body.contains(&format!("# TYPE {name}")), "missing TYPE for {name}");
    }
    assert!(
        body.contains(&format!(
            "rustdesk_build_info{{version=\"{}\"}} 1",
            env!("CARGO_PKG_VERSION")
        )),
        "build info version missing: {body}"
    );
    assert_eq!(
        common::metric_value(&body, "rustdesk_relay_sessions_denied_total{reason=\"quota\"}"),
        Some(0)
    );
    assert_eq!(
        common::metric_value(&body, "rustdesk_relay_sessions_denied_total{reason=\"drain\"}"),
        Some(0)
    );
    assert_eq!(
        common::metric_value(&body, "rustdesk_relay_sessions_active"),
        Some(0)
    );

    // Every other method or path is a 404 and closes.
    for request in [
        "POST /metrics HTTP/1.1\r\nHost: local\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: local\r\n\r\n",
        "GET /nope HTTP/1.1\r\nHost: local\r\n\r\n",
        "GET /metrics?x=1 HTTP/1.1\r\nHost: local\r\n\r\n",
    ] {
        let raw = common::http_get(metrics_port, request).await;
        assert!(
            raw.starts_with("HTTP/1.1 404 Not Found\r\n"),
            "{request:?} was not a 404: {raw:?}"
        );
    }

    // The default listener is loopback-only: a non-loopback dial is refused.
    let outside = std::net::TcpStream::connect_timeout(
        &SocketAddr::new(common::non_loopback_ipv4(), metrics_port),
        Duration::from_secs(2),
    );
    assert!(
        outside.is_err(),
        "the metrics listener answered on a non-loopback address"
    );

    // Traffic accounting: one tick accounts the forwarded frame, the final
    // remainder is added at teardown without double counting.
    let (mut ws, mut tcp) = common::pair(&relay, "metrics-pair", "metrics-id-a", "metrics-id-b").await;
    tcp.write_all(&common::framed(&[8u8; 65536])).await.unwrap();
    let got = timeout(5_000, ws.next())
        .await
        .expect("the metrics session did not relay")
        .expect("the metrics session was closed")
        .unwrap();
    assert_eq!(got.into_data().len(), 65536);
    hbb_common::sleep(3.2).await;
    let body = common::scrape_metrics(metrics_port).await;
    assert_eq!(
        common::metric_value(&body, "rustdesk_relay_sessions_active"),
        Some(1),
        "an active session must be counted:\n{body}"
    );
    assert_eq!(
        common::metric_value(&body, "rustdesk_relay_sessions_total"),
        Some(1)
    );
    assert_eq!(
        common::metric_value(&body, "rustdesk_relay_bytes_total"),
        Some(65536),
        "the per-tick delta must feed bytes_total:\n{body}"
    );

    tcp.write_all(&common::framed(&[9u8; 32768])).await.unwrap();
    timeout(5_000, ws.next())
        .await
        .expect("the second frame did not relay")
        .expect("the session was closed before the second frame")
        .unwrap();
    drop(ws);
    drop(tcp);
    let mut body = String::new();
    for _ in 0..50 {
        body = common::scrape_metrics(metrics_port).await;
        if common::metric_value(&body, "rustdesk_relay_sessions_active") == Some(0)
            && common::metric_value(&body, "rustdesk_relay_history_entries") == Some(1)
        {
            break;
        }
        hbb_common::sleep(0.1).await;
    }
    assert_eq!(
        common::metric_value(&body, "rustdesk_relay_sessions_active"),
        Some(0),
        "the teardown must leave the active gauge:\n{body}"
    );
    assert_eq!(
        common::metric_value(&body, "rustdesk_relay_bytes_total"),
        Some(98304),
        "the final tail must be added exactly once:\n{body}"
    );
    assert_eq!(
        common::metric_value(&body, "rustdesk_relay_history_entries"),
        Some(1)
    );

    // A slow client (no request line) is closed by the read deadline while the
    // listener keeps serving.
    let mut slow = TcpStream::connect((Ipv4Addr::LOCALHOST, metrics_port))
        .await
        .unwrap();
    let closed = timeout(15_000, slow.read(&mut [0u8; 1])).await;
    assert!(
        matches!(closed, Ok(Ok(0)) | Ok(Err(_))),
        "the slow metrics connection was not closed: {closed:?}"
    );
    common::wait_for_metrics(metrics_port).await;

    // At most eight concurrent connections are served; excess is closed
    // promptly without a response.
    let mut held = Vec::new();
    for _ in 0..8 {
        held.push(
            TcpStream::connect((Ipv4Addr::LOCALHOST, metrics_port))
                .await
                .unwrap(),
        );
    }
    hbb_common::sleep(0.3).await;
    for _ in 0..4 {
        let mut excess = TcpStream::connect((Ipv4Addr::LOCALHOST, metrics_port))
            .await
            .unwrap();
        excess
            .write_all(b"GET /metrics HTTP/1.1\r\nHost: local\r\n\r\n")
            .await
            .unwrap();
        let response = common::read_available(&mut excess, 3_000).await;
        assert!(
            response.is_empty(),
            "an excess metrics connection was served: {response:?}"
        );
    }
    drop(held);

    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died during the metrics flow"
    );


    // METRICS_PORT=0 disables the listener; the relay keeps serving.
    let disabled = common::start_hbbr_env(&[("METRICS_PORT", "0")]).await;
    assert!(
        !common::console_query(disabled.addr.port(), "h").await.is_empty(),
        "the relay with metrics disabled does not answer its console"
    );
    let mut disabled_log = String::new();
    for _ in 0..30 {
        disabled_log = std::fs::read_to_string(&disabled.log_path).unwrap_or_default();
        if disabled_log.contains("Metrics endpoint disabled") {
            break;
        }
        hbb_common::sleep(0.1).await;
    }
    assert!(
        disabled_log.contains("Metrics endpoint disabled (METRICS_PORT=0)"),
        "the disabled endpoint is not stated in the log:\n{disabled_log}"
    );

    // An occupied metrics port is fail-soft: the relay still serves.
    let occupied = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let occupied_port = occupied.local_addr().unwrap().port().to_string();
    let soft = common::start_hbbr_env(&[("METRICS_PORT", occupied_port.as_str())]).await;
    assert!(
        !common::console_query(soft.addr.port(), "h").await.is_empty(),
        "the relay with an occupied metrics port does not answer its console"
    );
    let mut soft_log = String::new();
    for _ in 0..30 {
        soft_log = std::fs::read_to_string(&soft.log_path).unwrap_or_default();
        if soft_log.contains("Metrics listener on") && soft_log.contains("failed") {
            break;
        }
        hbb_common::sleep(0.1).await;
    }
    assert!(
        soft_log.contains("Metrics listener on") && soft_log.contains("failed"),
        "the bind failure is not stated in the log:\n{soft_log}"
    );

    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died after the metrics hardening flow"
    );
}
