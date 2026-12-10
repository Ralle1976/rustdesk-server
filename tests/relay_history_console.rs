//! Real-binary acceptance checks for the session history ring: final-bytes
//! accounting, end-reason classification, capacity eviction and `clear`.

use hbb_common::{
    futures_util::stream::StreamExt,
    timeout,
    tokio::io::AsyncWriteExt,
};

mod common;

/// Closes both legs with an orderly websocket close frame and a TCP FIN, so
/// the relay classifies the end as `closed` rather than `error`.
async fn close_cleanly(
    ws: &mut tokio_tungstenite::WebSocketStream<hbb_common::tokio::net::TcpStream>,
    tcp: &mut hbb_common::tokio::net::TcpStream,
) {
    ws.close(None).await.unwrap();
    tcp.shutdown().await.unwrap();
}

#[test]
fn history_records_finished_sessions_with_end_reason_and_traffic() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let mut relay = common::start_hbbr_env(&[("HISTORY_CAPACITY", "2"), ("METRICS_PORT", "0")]).await;
    let port = relay.addr.port();

    // A short clean session: 64 KiB transferred in less than one usage tick, so
    // the entry's MB figure can only be right if the final task total is used.
    let (mut ws, mut tcp) = common::pair(&relay, "hist-1", "hist-1-ws", "hist-1-tcp").await;
    tcp.write_all(&common::framed(&[5u8; 65536])).await.unwrap();
    let got = timeout(5_000, ws.next())
        .await
        .expect("the short session did not relay")
        .expect("the short session was closed")
        .unwrap();
    assert_eq!(got.into_data().len(), 65536);
    close_cleanly(&mut ws, &mut tcp).await;
    drop(ws);
    drop(tcp);

    let out = common::wait_for_console(port, "history", "hist-1:").await;
    let line = out
        .lines()
        .find(|line| line.starts_with("hist-1:"))
        .expect("the finished session is missing from history");
    assert!(line.contains("closed"), "clean close misclassified: {line}");
    assert!(
        line.contains("0.06MB"),
        "the final partial-tick bytes are missing: {line}"
    );
    // id_a is the pairing (tcp) leg, id_b the parked (websocket) leg.
    assert!(
        line.contains("hist-1-tcp <-> hist-1-ws"),
        "both announced IDs are missing: {line}"
    );
    assert!(
        common::console_query(port, "usage").await.trim().is_empty(),
        "the live usage view still lists the finished session"
    );

    // Operator kill.
    let (ws2, tcp2) = common::pair(&relay, "hist-2", "hist-2-ws", "hist-2-tcp").await;
    assert_eq!(common::console_query(port, "kill hist-2").await, "true\n");
    let out = common::wait_for_console(port, "history", "hist-2:").await;
    let line = out
        .lines()
        .find(|line| line.starts_with("hist-2:"))
        .expect("the killed session is missing from history");
    assert!(line.contains("killed"), "kill misclassified: {line}");
    drop(ws2);
    drop(tcp2);

    // Capacity: a third finished session evicts the oldest entry.
    let (mut ws3, mut tcp3) = common::pair(&relay, "hist-3", "hist-3-ws", "hist-3-tcp").await;
    tcp3.write_all(&common::framed(&[6u8; 1024])).await.unwrap();
    timeout(5_000, ws3.next())
        .await
        .expect("the third session did not relay")
        .expect("the third session was closed")
        .unwrap();
    close_cleanly(&mut ws3, &mut tcp3).await;
    drop(ws3);
    drop(tcp3);
    common::wait_for_console(port, "history", "hist-3:").await;

    let out = common::console_query(port, "history").await;
    assert_eq!(out.lines().count(), 2, "the ring must stay at capacity: {out}");
    assert!(!out.contains("hist-1:"), "the oldest entry must be evicted: {out}");
    assert!(out.contains("hist-2:") && out.contains("hist-3:"), "{out}");
    assert!(
        out.lines().next().unwrap_or_default().starts_with("hist-3:"),
        "newest entry must come first: {out}"
    );
    assert_eq!(
        common::console_query(port, "history 1").await.lines().count(),
        1
    );
    assert_eq!(
        common::console_query(port, "history abc").await.lines().count(),
        2,
        "an invalid argument must answer the bare query"
    );

    assert_eq!(
        common::console_query(port, "history clear").await,
        "cleared\n"
    );
    assert!(common::console_query(port, "history").await.is_empty());

    // Recording continues after a clear.
    let (mut ws4, mut tcp4) = common::pair(&relay, "hist-4", "hist-4-ws", "hist-4-tcp").await;
    close_cleanly(&mut ws4, &mut tcp4).await;
    drop(ws4);
    drop(tcp4);
    let out = common::wait_for_console(port, "history", "hist-4:").await;
    assert_eq!(out.lines().count(), 1, "a cleared ring must record again: {out}");

    // A leg receive error (abrupt websocket drop, no close frame) is classified
    // as `error`, not as a clean close (H8).
    let (ws5, _tcp5) = common::pair(&relay, "hist-5", "hist-5-ws", "hist-5-tcp").await;
    drop(ws5);
    let out = common::wait_for_console(port, "history", "hist-5:").await;
    let line = out
        .lines()
        .find(|line| line.starts_with("hist-5:"))
        .expect("the errored session is missing from history");
    assert!(line.contains("error"), "leg receive error misclassified: {line}");

    // A denied pair-up leaves no history entry (H7).
    assert!(
        common::console_query(port, "quota 1")
            .await
            .starts_with("cap: 1\n"),
        "the history relay did not accept a live quota cap"
    );
    let (mut ws6, mut tcp6) = common::pair(&relay, "hist-6", "hist-6-id", "hist-6-peer").await;
    let mut denied_ws = common::park_leg(&relay, "hist-7", "hist-6-id").await;
    let mut denied_tcp = common::tcp_leg(&relay, "hist-7", "hist-7-peer").await;
    let leaked = common::read_available(&mut denied_tcp, 3_000).await;
    assert!(leaked.is_empty(), "a denied tcp leg received bytes: {leaked:?}");
    let closed = timeout(3_000, denied_ws.next()).await;
    assert!(
        matches!(closed, Ok(None) | Ok(Some(Err(_)))),
        "a denied websocket leg stayed open: {closed:?}"
    );
    let out = common::console_query(port, "history").await;
    assert!(
        !out.contains("hist-7:"),
        "a denied pair was recorded in history: {out}"
    );
    close_cleanly(&mut ws6, &mut tcp6).await;
    drop(ws6);
    drop(tcp6);

    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died during the history flow"
    );
}
