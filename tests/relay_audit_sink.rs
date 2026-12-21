//! Real-binary acceptance checks for the Wave 6 audit sink: redacted JSONL
//! by default, clear addresses only behind `AUDIT_SINK_REDACT=off`, the sink
//! runs independently of the history ring, and a pair whose registry entry
//! was replaced by a reused pair id still leaves the truthful `superseded`
//! audit line.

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

/// Polls the audit file until a line parses as JSON and carries `uuid`,
/// or panics after ~5s with a message that names only the pair id — never a
/// raw leg address (zero-leak discipline: the `off`-variant test compares
/// addresses but must not print them).
async fn wait_for_audit_record(path: &std::path::Path, uuid: &str) -> serde_json::Value {
    for _ in 0..50 {
        if let Ok(raw) = std::fs::read_to_string(path) {
            for line in raw.lines() {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
                    if value["uuid"] == uuid {
                        return value;
                    }
                }
            }
        }
        hbb_common::sleep(0.1).await;
    }
    panic!("the audit line for {uuid} never landed in {}", path.display());
}

/// Polls until the audit file holds at least `n` lines, so a teardown write
/// that is still in flight cannot make the assertions read a stale file.
async fn wait_for_audit_lines(path: &std::path::Path, n: usize) -> String {
    for _ in 0..50 {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if raw.lines().count() >= n {
                return raw;
            }
        }
        hbb_common::sleep(0.1).await;
    }
    panic!("the audit file never reached {n} lines");
}

/// One relayed transfer + clean close: the smallest session whose audit line
/// carries nonzero bytes and reason `closed`.
async fn run_short_session(
    relay: &common::Relay,
    uuid: &str,
    ws_id: &str,
    tcp_id: &str,
) {
    let (mut ws, mut tcp) = common::pair(relay, uuid, ws_id, tcp_id).await;
    tcp.write_all(&common::framed(&[7u8; 65536])).await.unwrap();
    let got = timeout(5_000, ws.next())
        .await
        .expect("the short session did not relay")
        .expect("the short session was closed")
        .unwrap();
    assert_eq!(got.into_data().len(), 65536);
    close_cleanly(&mut ws, &mut tcp).await;
    drop(ws);
    drop(tcp);
}

#[test]
fn audit_sink_persists_redacted_lines_by_default() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let work = tempfile::TempDir::new().unwrap();
    let sink_path = work.path().join("audit.jsonl");
    // HISTORY_CAPACITY=0 disables the memory ring but must NOT disable the
    // sink: the knobs are independent (the ring is bounded memory, the file
    // is the operator's persistence decision).
    let relay = common::start_hbbr_env(&[
        ("AUDIT_SINK_FILE", sink_path.to_str().unwrap()),
        ("HISTORY_CAPACITY", "0"),
        ("METRICS_PORT", "0"),
    ]).await;
    run_short_session(&relay, "audit-1", "audit-1-ws", "audit-1-tcp").await;

    let record = wait_for_audit_record(&sink_path, "audit-1").await;
    assert_eq!(record["reason"], "closed");
    assert!(
        record["bytes"].as_u64().unwrap_or(0) >= 65536,
        "the final partial-tick bytes are missing"
    );
    assert_eq!(record["a"], "<redacted>");
    assert_eq!(record["b"], "<redacted>");
    assert_eq!(record["id_a"], "audit-1-tcp");
    assert_eq!(record["id_b"], "audit-1-ws");
    assert_eq!(record["superseded"], false);
    assert!(record["ts"].as_u64().unwrap_or(0) > 0);
    let raw = std::fs::read_to_string(&sink_path).unwrap();
    assert_eq!(raw.lines().count(), 1, "one session, one audit line: {raw}");
    for line in raw.lines() {
        serde_json::from_str::<serde_json::Value>(line)
            .unwrap_or_else(|err| panic!("not json: {err}: {line}"));
    }
}

#[test]
fn audit_sink_redact_off_writes_clear_addresses() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run_redact_off());
}

async fn run_redact_off() {
    let work = tempfile::TempDir::new().unwrap();
    let sink_path = work.path().join("audit.jsonl");
    let relay = common::start_hbbr_env(&[
        ("AUDIT_SINK_FILE", sink_path.to_str().unwrap()),
        ("AUDIT_SINK_REDACT", "off"),
        ("METRICS_PORT", "0"),
    ]).await;
    run_short_session(&relay, "audit-2", "a2-ws", "a2-tcp").await;

    let record = wait_for_audit_record(&sink_path, "audit-2").await;
    let a = record["a"]
        .as_str()
        .expect("the pairing leg address must be clear text");
    let b = record["b"]
        .as_str()
        .expect("the parked leg address must be clear text");
    // Compare only — never print a clear leg address (zero-leak discipline).
    let host = relay.addr.ip().to_string();
    assert!(
        a.starts_with(&host) && a.ends_with("4321:") || a.contains(':'),
        "the pairing-leg address does not look like clear text"
    );
    assert_ne!(a, "<redacted>");
    assert_ne!(b, "<redacted>");
}

#[test]
fn audit_sink_keeps_the_superseded_truth_on_pair_id_reuse() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run_superseded());
}

async fn run_superseded() {
    let work = tempfile::TempDir::new().unwrap();
    let sink_path = work.path().join("audit.jsonl");
    let relay = common::start_hbbr_env(&[
        ("AUDIT_SINK_FILE", sink_path.to_str().unwrap()),
        ("METRICS_PORT", "0"),
    ]).await;
    let port = relay.addr.port();

    // Leg set A pairs under pair id `audit-3`.
    let (mut ws_a, mut tcp_a) =
        common::pair(&relay, "audit-3", "a3-ws", "a3-tcp").await;
    // Leg set B re-parks under the SAME pair id while A is relaying; its
    // pair-up replaces A's registry entry (the stage-4 residual scenario).
    let mut ws_b = common::park_leg(&relay, "audit-3", "a3-ws2").await;
    let mut tcp_b = common::tcp_leg(&relay, "audit-3", "a3-tcp2").await;
    // B's admission replaces the registry entry; the `quota` view gains B's
    // announced IDs — deterministic proof that the replacement happened.
    common::wait_for_console(port, "quota", "a3-tcp2: 1").await;
    // A closes while B's entry owns the registry: A's teardown must leave
    // the superseded audit line instead of silently dropping the session.
    close_cleanly(&mut ws_a, &mut tcp_a).await;
    drop(ws_a);
    drop(tcp_a);
    let superseded = wait_for_audit_record(&sink_path, "audit-3").await;
    assert_eq!(superseded["superseded"], true);
    assert_eq!(superseded["id_a"], "a3-tcp");
    assert_eq!(superseded["id_b"], "a3-ws");
    assert_eq!(superseded["reason"], "closed");
    // B ends later with its own entry: a normal (non-superseded) line.
    tcp_b.write_all(&common::framed(&[9u8; 1024])).await.unwrap();
    let got = timeout(5_000, ws_b.next())
        .await
        .expect("leg set B did not relay")
        .expect("leg set B was closed")
        .unwrap();
    assert_eq!(got.into_data().len(), 1024);
    close_cleanly(&mut ws_b, &mut tcp_b).await;
    drop(ws_b);
    drop(tcp_b);
    // Both lines exist and carry the two leg sets' identities correctly.
    let raw = wait_for_audit_lines(&sink_path, 2).await;
    let mut superseded_count = 0;
    let mut normal_count = 0;
    for line in raw.lines() {
        let value: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|err| panic!("not json: {err}: {line}"));
        if value["uuid"] == "audit-3" {
            if value["superseded"] == true {
                superseded_count += 1;
                assert_eq!(value["id_a"], "a3-tcp");
                assert_eq!(value["id_b"], "a3-ws");
            } else {
                normal_count += 1;
                assert_eq!(value["id_a"], "a3-tcp2");
                assert_eq!(value["id_b"], "a3-ws2");
            }
        }
    }
    assert_eq!(superseded_count, 1, "exactly one superseded line: {raw}");
    assert_eq!(normal_count, 1, "exactly one normal line: {raw}");
}
