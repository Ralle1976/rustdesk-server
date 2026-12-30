//! A first-party relay pair must be admitted. The upstream controlled leg
//! announces no client id at all (`RequestRelay { licence_key, uuid,
//! ..Default::default() }`), and the pair-up gate once read that absent id as
//! an invalid quota key, so every real RustDesk relay session was refused as
//! a quota violation before it ever relayed a byte.

use hbb_common::{
    futures_util::stream::StreamExt,
    timeout,
    tokio::io::AsyncWriteExt,
};

mod common;

#[test]
fn a_pair_without_an_announced_id_is_admitted() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let metrics_port = common::free_loopback_port();
    let relay = common::start_hbbr_env(&[("METRICS_PORT", &metrics_port.to_string())]).await;
    let port = relay.addr.port();

    // The controlling leg announces the peer id, the controlled leg announces
    // none: the shape the upstream client sends.
    let (mut ws, mut tcp) = common::pair(&relay, "first-party-1", "office-pc", "").await;

    let sessions = common::console_query(port, "sessions").await;
    assert!(
        sessions.contains("first-party-1: ") && sessions.contains("<->"),
        "the pair with an absent announced id is not live: {sessions}"
    );

    // It relays: the pair is not only listed, it carries traffic.
    tcp.write_all(&common::framed(&[7u8; 512])).await.unwrap();
    let got = timeout(3_000, ws.next())
        .await
        .expect("the relay did not forward the payload")
        .expect("the relay dropped the leg")
        .unwrap();
    assert_eq!(got.into_data().len(), 512, "the payload was extended");

    // The absent id is no quota key; the announced one still is.
    let quota = common::console_query(port, "quota").await;
    assert!(
        quota.contains("office-pc: 1"),
        "the announced id is not the quota key: {quota}"
    );
    for line in quota.lines().filter(|line| !line.starts_with("cap:")) {
        assert!(
            !line.starts_with(':'),
            "an absent announced id became a quota key: {quota}"
        );
    }

    // The pair-up gate refused nothing.
    common::wait_for_metrics(metrics_port).await;
    let metrics = common::scrape_metrics(metrics_port).await;
    assert!(
        metrics.contains("rustdesk_relay_sessions_denied_total{reason=\"quota\"} 0"),
        "the pair was denied at the quota gate: {metrics}"
    );
}

/// An announced ID the client did not send reads as a placeholder: the
/// first-party controlled leg announces none, and an empty column would look
/// like a broken line.
#[test]
fn an_absent_announced_id_reads_as_a_placeholder() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run_placeholder());
}

async fn run_placeholder() {
    let relay = common::start_hbbr_env(&[]).await;
    let port = relay.addr.port();
    let (mut ws, mut tcp) = common::pair(&relay, "first-party-2", "office-pc", "").await;

    ws.close(None).await.unwrap();
    tcp.shutdown().await.unwrap();
    drop(ws);
    drop(tcp);

    let history = common::wait_for_console(port, "history", "first-party-2").await;
    assert!(
        history.contains("- <-> office-pc"),
        "the absent announced ID is not a placeholder: {history}"
    );
}
