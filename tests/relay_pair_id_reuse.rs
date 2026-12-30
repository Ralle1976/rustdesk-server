//! Real-binary acceptance check for the pair-id gate: a second pair announcing
//! the pair id of a live session is refused, so the running session stays
//! listed, killable and part of the history.

use std::net::IpAddr;

use hbb_common::{futures_util::stream::StreamExt, timeout, tokio::io::AsyncWriteExt};

mod common;

/// Masks the host's leg address, so a failing assertion cannot print it.
fn redacted(text: &str, host: &IpAddr) -> String {
    text.replace(&host.to_string(), "<host>")
}

/// Polls the relay log until at least `n` lines contain `needle`.
async fn wait_for_log_lines(
    path: &std::path::Path,
    needle: &str,
    n: usize,
    host: &IpAddr,
) -> String {
    for _ in 0..50 {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if raw.lines().filter(|line| line.contains(needle)).count() >= n {
                return raw;
            }
        }
        hbb_common::sleep(0.1).await;
    }
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    panic!(
        "the log never held {n} lines with {needle:?}: {}",
        redacted(&raw, host)
    );
}

#[test]
fn second_pair_with_a_live_pair_id_is_refused() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let metrics_port = common::free_loopback_port();
    let mut relay = common::start_hbbr_env(&[("METRICS_PORT", &metrics_port.to_string())]).await;
    let port = relay.addr.port();
    let host = relay.addr.ip();
    let uuid = "reuse-live";

    // Pair 1 goes live.
    let (mut ws1, mut tcp1) = common::pair(&relay, uuid, "office-pc", "home-lt").await;
    let sessions = common::console_query(port, "sessions").await;
    assert!(
        sessions.contains("<->") && !sessions.contains("waiting from"),
        "pair 1 is not listed as live: {}",
        redacted(&sessions, &host)
    );

    // Pair 2 announces the same pair id with both legs: the relay closes both
    // without relaying a byte.
    let mut ws2 = common::ws_leg(&relay, uuid, "uninvited-ws").await;
    let mut tcp2 = common::tcp_leg(&relay, uuid, "uninvited-tcp").await;
    assert!(
        common::closed_by_peer(&mut tcp2, 3_000).await,
        "a refused tcp leg stayed open"
    );
    let closed = timeout(3_000, ws2.next()).await;
    assert!(
        matches!(closed, Ok(None) | Ok(Some(Err(_)))),
        "a refused websocket leg stayed open: {closed:?}"
    );

    // Pair 1 is untouched: it is the only listed session and still relays.
    let sessions = common::console_query(port, "sessions").await;
    let live = sessions.lines().filter(|line| line.contains("<->")).count();
    assert_eq!(live, 1, "the live pair id must list one session");
    assert!(
        sessions.contains(&format!("{uuid}: ")) && !sessions.contains("waiting from"),
        "pair 1 lost its registry entry: {}",
        redacted(&sessions, &host)
    );
    tcp1.write_all(&common::framed(&[5u8; 64])).await.unwrap();
    let got = timeout(3_000, ws1.next())
        .await
        .expect("the live session stopped relaying after a refused reuse")
        .expect("the live session was closed by a refused reuse")
        .unwrap();
    assert_eq!(got.into_data(), vec![5u8; 64]);

    // Both refusals are counted; the log warns once per pair id.
    let body = common::scrape_metrics(metrics_port).await;
    assert_eq!(
        common::metric_value(
            &body,
            "rustdesk_relay_sessions_denied_total{reason=\"in_use\"}"
        ),
        Some(2)
    );
    wait_for_log_lines(&relay.log_path, "pair id already in use", 1, &host).await;
    // The denial counter is incremented before the warn is written, so a
    // second warn line can still be on its way: give it a moment, then count.
    hbb_common::sleep(0.3).await;
    let log = std::fs::read_to_string(&relay.log_path).unwrap_or_default();
    let warns = log
        .lines()
        .filter(|line| line.contains("pair id already in use"))
        .count();
    assert_eq!(
        warns,
        1,
        "the pair-id refusal must warn once per pair id: {}",
        redacted(&log, &host)
    );

    // The operator kills the one session that owns the id: both legs close.
    assert_eq!(
        common::console_query(port, &format!("kill {uuid}")).await,
        "true\n"
    );
    let ended = timeout(3_000, ws1.next()).await;
    assert!(
        matches!(ended, Ok(None) | Ok(Some(Err(_)))),
        "kill did not close the live session: {ended:?}"
    );

    // The ended session is part of the history with pair 1's identity.
    let history = common::wait_for_console(port, "history", "office-pc <-> home-lt").await;
    assert!(
        history.contains(&format!("{uuid}: ")) && history.contains("killed"),
        "the killed session is missing from the history: {history}"
    );
    let body = common::scrape_metrics(metrics_port).await;
    assert_eq!(
        common::metric_value(&body, "rustdesk_relay_history_entries"),
        Some(1)
    );

    // The id is free again once its session ended: a fresh pair is admitted.
    let (_ws3, _tcp3) = common::pair(&relay, uuid, "retry-ws", "retry-tcp").await;
    let body = common::scrape_metrics(metrics_port).await;
    assert_eq!(
        common::metric_value(&body, "rustdesk_relay_sessions_active"),
        Some(1)
    );

    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died during the pair-id reuse flow"
    );
}

/// Drain wins over the pair-id gate, as it does over the quota gate at
/// pair-up (Q9): a refusal during a drain always counts as `drain`.
#[test]
fn a_live_pair_id_refused_while_draining_counts_as_drain() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run_drain_first());
}

async fn run_drain_first() {
    let metrics_port = common::free_loopback_port();
    let relay = common::start_hbbr_env(&[("METRICS_PORT", &metrics_port.to_string())]).await;
    let port = relay.addr.port();
    let (ws1, tcp1) = common::pair(&relay, "drain-live", "office-pc", "home-lt").await;
    assert_eq!(
        common::console_query(port, "drain on").await,
        "DRAINING: on\n"
    );

    // Both legs are closed exactly as under the pair-id gate.
    let mut ws2 = common::ws_leg(&relay, "drain-live", "uninvited-ws").await;
    let mut tcp2 = common::tcp_leg(&relay, "drain-live", "uninvited-tcp").await;
    assert!(
        common::closed_by_peer(&mut tcp2, 3_000).await,
        "the tcp leg refused by the drain gate stayed open"
    );
    let closed = timeout(3_000, ws2.next()).await;
    assert!(
        matches!(closed, Ok(None) | Ok(Some(Err(_)))),
        "the websocket leg refused by the drain gate stayed open: {closed:?}"
    );

    // Each counter moves before its leg's socket closes, so both legs are counted.
    common::wait_for_metrics(metrics_port).await;
    let body = common::scrape_metrics(metrics_port).await;
    assert_eq!(
        common::metric_value(
            &body,
            "rustdesk_relay_sessions_denied_total{reason=\"drain\"}"
        ),
        Some(2)
    );
    assert_eq!(
        common::metric_value(
            &body,
            "rustdesk_relay_sessions_denied_total{reason=\"in_use\"}"
        ),
        Some(0)
    );

    drop(ws2);
    drop(tcp2);
    drop(ws1);
    drop(tcp1);
    assert_eq!(
        common::console_query(port, "drain off").await,
        "DRAINING: off\n"
    );
}
