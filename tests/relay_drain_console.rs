//! Real-binary acceptance checks for drain mode: no new waiting legs, no new
//! pairs, live sessions untouched, denial accounting and the warn rate rule.

use hbb_common::{
    futures_util::{sink::SinkExt, stream::StreamExt},
    timeout,
    tokio::io::AsyncWriteExt,
};

mod common;

#[test]
fn drain_mode_gates_new_legs_and_keeps_live_sessions() {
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
        ("HISTORY_CAPACITY", "0"),
    ])
    .await;
    let port = relay.addr.port();

    assert_eq!(common::console_query(port, "drain").await, "DRAINING: off\n");

    // One live session that must survive the drain window.
    let (mut ws, mut tcp) = common::pair(&relay, "drain-live", "drain-id-a", "drain-id-b").await;
    tcp.write_all(&common::framed(&[3u8; 16])).await.unwrap();
    let got = timeout(3_000, ws.next())
        .await
        .expect("the live session did not relay before drain")
        .expect("the live session closed before drain")
        .unwrap();
    assert_eq!(got.into_data(), vec![3u8; 16]);

    // A leg that parks before drain starts is not swept by the flag.
    let mut parked_ws = common::park_leg(&relay, "drain-parked", "drain-parked-id").await;

    assert_eq!(
        common::console_query(port, "drain on").await,
        "DRAINING: on\n"
    );
    assert_eq!(
        common::console_query(port, "drain banana").await,
        "DRAINING: on\n"
    );
    let body = common::scrape_metrics(metrics_port).await;
    assert_eq!(
        common::metric_value(&body, "rustdesk_relay_drain_active"),
        Some(1),
        "the drain gauge must read 1 while draining"
    );

    // The live session keeps relaying.
    tcp.write_all(&common::framed(&[4u8; 16])).await.unwrap();
    let got = timeout(3_000, ws.next())
        .await
        .expect("the live session stopped relaying during drain")
        .expect("the live session was cut by drain")
        .unwrap();
    assert_eq!(got.into_data(), vec![4u8; 16]);

    // A fresh leg is refused at park time: no waiting slot, socket closed.
    let mut fresh = common::ws_client(relay.ws_addr).await;
    fresh
        .send(tungstenite::Message::Binary(
            common::request_relay_msg("drain-fresh", "drain-fresh-id").into(),
        ))
        .await
        .unwrap();
    let closed = timeout(3_000, fresh.next()).await;
    assert!(
        matches!(closed, Ok(None) | Ok(Some(Err(_)))),
        "a fresh leg parked during drain: {closed:?}"
    );
    let sessions = common::console_query(port, "sessions").await;
    assert!(
        !sessions.contains("drain-fresh"),
        "a leg refused at park time was listed: {sessions}"
    );

    // The leg parked before drain is not paired: its counterpart is refused at
    // the pair-up gate and both sockets close.
    let mut parked_tcp = common::tcp_leg(&relay, "drain-parked", "drain-parked-peer").await;
    let leaked = common::read_available(&mut parked_tcp, 3_000).await;
    assert!(leaked.is_empty(), "a drained pair's tcp leg received bytes: {leaked:?}");
    let closed = timeout(3_000, parked_ws.next()).await;
    assert!(
        matches!(closed, Ok(None) | Ok(Some(Err(_)))),
        "a pre-drain parked leg was paired during drain: {closed:?}"
    );
    assert!(!common::console_query(port, "sessions").await.contains("drain-parked"));

    // Retry storm: every attempt is counted, but one warn per pair id.
    for _ in 0..3 {
        let mut retry = common::ws_client(relay.ws_addr).await;
        retry
            .send(tungstenite::Message::Binary(
                common::request_relay_msg("drain-retry", "drain-retry-id").into(),
            ))
            .await
            .unwrap();
        let closed = timeout(3_000, retry.next()).await;
        assert!(
            matches!(closed, Ok(None) | Ok(Some(Err(_)))),
            "a retry leg parked during drain: {closed:?}"
        );
    }
    let body = common::scrape_metrics(metrics_port).await;
    assert_eq!(
        common::metric_value(
            &body,
            "rustdesk_relay_sessions_denied_total{reason=\"drain\"}"
        ),
        Some(5),
        "three retries plus the fresh and parked denials must be counted:\n{body}"
    );
    let mut warns = 0;
    for _ in 0..20 {
        let log = std::fs::read_to_string(&relay.log_path).unwrap_or_default();
        warns = log
            .lines()
            .filter(|line| line.contains("drain-retry") && line.contains("drain gate"))
            .count();
        if warns > 0 {
            // Give a possible second (buggy) line time to appear.
            hbb_common::sleep(0.2).await;
            let log = std::fs::read_to_string(&relay.log_path).unwrap_or_default();
            warns = log
                .lines()
                .filter(|line| line.contains("drain-retry") && line.contains("drain gate"))
                .count();
            break;
        }
        hbb_common::sleep(0.1).await;
    }
    assert_eq!(warns, 1, "the retry storm must produce exactly one warn line");

    // Leaving drain restores pairing.
    assert_eq!(
        common::console_query(port, "drain off").await,
        "DRAINING: off\n"
    );
    let body = common::scrape_metrics(metrics_port).await;
    assert_eq!(
        common::metric_value(&body, "rustdesk_relay_drain_active"),
        Some(0),
        "the drain gauge must read 0 after leaving drain"
    );
    let (mut ws_after, mut tcp_after) =
        common::pair(&relay, "drain-after", "drain-after-id", "drain-after-peer").await;
    tcp_after
        .write_all(&common::framed(&[5u8; 8]))
        .await
        .unwrap();
    let got = timeout(3_000, ws_after.next())
        .await
        .expect("pairing did not recover after drain off")
        .expect("the recovered pair was closed")
        .unwrap();
    assert_eq!(got.into_data(), vec![5u8; 8]);

    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died during the drain flow"
    );
}
