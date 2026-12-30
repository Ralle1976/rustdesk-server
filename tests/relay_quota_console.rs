//! Real-binary acceptance checks for the per-ID relay quota: the pair-up gate,
//! slot release on teardown, the shared-ID join and the console surface.

use hbb_common::{
    futures_util::stream::StreamExt,
    timeout,
    tokio::io::AsyncWriteExt,
};

mod common;

#[test]
fn quota_console_gates_pair_ups_per_announced_id() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let mut relay = common::start_hbbr_env(&[
        ("MAX_SESSIONS_PER_ID", "1"),
        ("HISTORY_CAPACITY", "0"),
        ("METRICS_PORT", "0"),
    ])
    .await;
    let port = relay.addr.port();

    let help = common::console_query(port, "h").await;
    for cmd in ["quota(q)", "drain(d)", "history(hy)"] {
        assert!(help.contains(cmd), "help misses {cmd}: {help}");
    }
    assert_eq!(common::console_query(port, "quota").await, "cap: 1\n");
    assert_eq!(common::console_query(port, "quota abc").await, "cap: 1\n");
    assert_eq!(common::console_query(port, "quota 70000").await, "cap: 1\n");

    // A first pair occupies one slot for each announced ID.
    let (mut ws, mut tcp) = common::pair(&relay, "quota-pair-1", "quota-alpha", "quota-beta").await;
    let listed = common::wait_for_console(port, "quota", "quota-alpha: 1").await;
    assert!(
        listed.contains("quota-beta: 1"),
        "the ranking misses the second announced ID: {listed}"
    );

    // A third leg announcing alpha with a fresh partner is refused: both
    // sockets close and the pair never reaches the sessions view.
    let mut denied_ws = common::park_leg(&relay, "quota-pair-2", "quota-alpha").await;
    let mut denied_tcp = common::tcp_leg(&relay, "quota-pair-2", "quota-gamma").await;
    let leaked = common::read_available(&mut denied_tcp, 3_000).await;
    assert!(leaked.is_empty(), "a denied tcp leg received bytes: {leaked:?}");
    let closed = timeout(3_000, denied_ws.next()).await;
    assert!(
        matches!(closed, Ok(None) | Ok(Some(Err(_)))),
        "a denied websocket leg stayed open: {closed:?}"
    );
    let sessions = common::console_query(port, "sessions").await;
    assert!(
        !sessions.contains("quota-pair-2"),
        "a denied pair was listed: {sessions}"
    );

    // The admitted pair is untouched by the denial and keeps relaying.
    tcp.write_all(&common::framed(&[9u8; 32])).await.unwrap();
    let got = timeout(3_000, ws.next())
        .await
        .expect("the admitted pair stopped relaying after a denial")
        .expect("the admitted pair was closed by a denial")
        .unwrap();
    assert_eq!(got.into_data(), vec![9u8; 32]);

    // Teardown releases the slot: the same ID pairs again.
    drop(ws);
    drop(tcp);
    common::wait_for_console_gone(port, "quota", "quota-alpha").await;
    let (mut ws2, mut tcp2) = common::pair(&relay, "quota-pair-3", "quota-alpha", "quota-gamma").await;
    tcp2.write_all(&common::framed(&[1u8; 8])).await.unwrap();
    let got = timeout(3_000, ws2.next())
        .await
        .expect("the re-paired session did not relay")
        .expect("the re-paired session was closed")
        .unwrap();
    assert_eq!(got.into_data(), vec![1u8; 8]);
    drop(ws2);
    drop(tcp2);
    common::wait_for_console_gone(port, "quota", "quota-alpha").await;

    // Both legs announcing the same ID consume one slot: with a cap of 1 the
    // pair can only be admitted if the join is distinct.
    let (_ws3, _tcp3) = common::pair(&relay, "quota-pair-4", "quota-same", "quota-same").await;
    let listed = common::console_query(port, "quota").await;
    assert!(
        listed.contains("quota-same: 1\n"),
        "a shared announced ID must consume exactly one slot: {listed}"
    );

    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died during the quota flow"
    );
}

#[test]
fn lowering_the_quota_never_cuts_live_sessions() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run_lowering());
}

async fn run_lowering() {
    // Quota off at start-up, so the three sessions below can be admitted before
    // the operator lowers the cap under live usage.
    let mut relay = common::start_hbbr_env(&[("METRICS_PORT", "0"), ("HISTORY_CAPACITY", "0")]).await;
    let port = relay.addr.port();

    let mut pairs = Vec::new();
    for i in 0..3u8 {
        let uuid = format!("cap-live-{i}");
        pairs.push(common::pair(&relay, &uuid, "cap-live-id", "cap-live-peer").await);
    }

    let out = common::console_query(port, "quota 1").await;
    assert!(out.starts_with("cap: 1\n"), "setter did not answer: {out}");
    assert!(
        out.contains("cap-live-id: 3"),
        "the ranking must keep listing over-cap IDs: {out}"
    );

    // All three keep relaying; the cap gates new pair-ups only.
    for (i, (ws, tcp)) in pairs.iter_mut().enumerate() {
        tcp.write_all(&common::framed(&[i as u8; 16])).await.unwrap();
        let got = timeout(3_000, ws.next())
            .await
            .expect("a live session stopped relaying after the cap was lowered")
            .expect("a live session was cut by the lowered cap")
            .unwrap();
        assert_eq!(got.into_data(), vec![i as u8; 16]);
    }

    // A fourth pair announcing the now-over-cap ID is refused.
    let mut denied_ws = common::park_leg(&relay, "cap-live-3", "cap-live-id").await;
    let mut denied_tcp = common::tcp_leg(&relay, "cap-live-3", "cap-live-peer").await;
    let leaked = common::read_available(&mut denied_tcp, 3_000).await;
    assert!(leaked.is_empty(), "a denied tcp leg received bytes: {leaked:?}");
    let closed = timeout(3_000, denied_ws.next()).await;
    assert!(
        matches!(closed, Ok(None) | Ok(Some(Err(_)))),
        "a denied websocket leg stayed open: {closed:?}"
    );

    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died during the quota-lowering flow"
    );
}

#[test]
fn refused_pair_id_reuse_takes_no_quota_slot() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run_reused_pair_id());
}

async fn run_reused_pair_id() {
    let mut relay = common::start_hbbr_env(&[
        ("MAX_SESSIONS_PER_ID", "2"),
        ("HISTORY_CAPACITY", "0"),
        ("METRICS_PORT", "0"),
    ])
    .await;
    let port = relay.addr.port();
    let uuid = "quota-reuse";

    // A live pair owns its pair id and holds one slot per announced ID.
    let (ws1, tcp1) = common::pair(&relay, uuid, "reuse-id-a", "reuse-id-b").await;
    let listed = common::wait_for_console(port, "quota", "reuse-id-a: 1").await;
    assert!(
        listed.contains("reuse-id-b: 1"),
        "the first pair was not admitted: {listed}"
    );

    // A second pair announcing the same pair id is refused before admission:
    // the slot counts of its announced IDs stay where the live pair left them.
    let mut ws2 = common::ws_leg(&relay, uuid, "reuse-id-a").await;
    let mut tcp2 = common::tcp_leg(&relay, uuid, "reuse-id-b").await;
    assert!(
        common::closed_by_peer(&mut tcp2, 3_000).await,
        "a refused tcp leg stayed open"
    );
    let closed = timeout(3_000, ws2.next()).await;
    assert!(
        matches!(closed, Ok(None) | Ok(Some(Err(_)))),
        "a refused websocket leg stayed open: {closed:?}"
    );
    let out = common::console_query(port, "quota").await;
    assert!(
        out.contains("reuse-id-a: 1\n") && out.contains("reuse-id-b: 1\n"),
        "the refused pair changed the slot counts: {out}"
    );

    // The live pair ends: its slots are released and the same IDs pair again.
    drop(ws1);
    drop(tcp1);
    drop(ws2);
    drop(tcp2);
    let out = common::wait_for_console_gone(port, "quota", "reuse-id-a").await;
    assert!(
        !out.contains("reuse-id-b"),
        "the ended pair leaked its quota slots: {out}"
    );
    let (_ws3, _tcp3) = common::pair(&relay, "quota-reuse-2", "reuse-id-a", "reuse-id-b").await;

    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died during the pair-id reuse flow"
    );
}
