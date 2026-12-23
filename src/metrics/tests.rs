use super::*;
use hbb_common::rendezvous_proto::{FetchLocalAddr, PunchHole, PunchHoleResponse};

/// The label values the exposition may ever carry.
const RESULT_VALUES: [&str; 8] = [
    "\"punch\"",
    "\"fetch_local_addr\"",
    "\"id_not_exist\"",
    "\"offline\"",
    "\"license_mismatch\"",
    "\"forwarded\"",
    "\"not_found\"",
    "\"invalid_uuid\"",
];

fn failure(failure: punch_hole_response::Failure) -> RendezvousMessage {
    let mut msg = RendezvousMessage::new();
    msg.set_punch_hole_response(PunchHoleResponse {
        failure: failure.into(),
        ..Default::default()
    });
    msg
}

fn punch_replies() -> [RendezvousMessage; 5] {
    let mut punch = RendezvousMessage::new();
    punch.set_punch_hole(PunchHole::default());
    let mut fetch = RendezvousMessage::new();
    fetch.set_fetch_local_addr(FetchLocalAddr::default());
    [
        punch,
        fetch,
        failure(punch_hole_response::Failure::ID_NOT_EXIST),
        failure(punch_hole_response::Failure::OFFLINE),
        failure(punch_hole_response::Failure::LICENSE_MISMATCH),
    ]
}

fn outcome(msg: &RendezvousMessage) -> Option<usize> {
    punch_result(msg).map(|result| result as usize)
}

fn snapshot() -> Vec<u64> {
    let load = |total: &AtomicU64| total.load(Ordering::SeqCst);
    [&REGISTER_PEER_TOTAL, &REGISTER_PK_TOTAL]
        .into_iter()
        .chain(PUNCH_TOTAL.iter())
        .chain(RELAY_TOTAL.iter())
        .chain([&ONLINE_REQUESTS_TOTAL])
        .map(load)
        .collect()
}

/// `(key, quoted value)` pairs of a sample line, empty when unlabelled.
fn labels(line: &str) -> Vec<(&str, &str)> {
    line.split_once('{')
        .and_then(|(_, rest)| rest.split_once('}'))
        .map(|(labels, _)| labels)
        .unwrap_or_default()
        .split(", ")
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| pair.split_once('='))
        .collect()
}

/// The counters are process-wide: every counting assertion lives in this one
/// test, concurrent tests would read each other's increments.
#[test]
fn counters_advance_once_per_counted_event() {
    let before = snapshot();
    count_register_peer("123456789");
    count_register_pk();
    count_relay_request(RelayResult::Forwarded);
    count_relay_request(RelayResult::NotFound);
    count_relay_request(RelayResult::InvalidUuid);
    count_online_request();
    for (i, reply) in punch_replies().iter().enumerate() {
        // The reply is classified exactly as the exposition labels it.
        assert_eq!(outcome(reply), Some(i));
        count_punch_request(reply);
    }
    let after = snapshot();
    assert_eq!(
        after,
        before.iter().map(|value| value + 1).collect::<Vec<_>>()
    );
    // The keep-alive loop is not a peer registration.
    count_register_peer(SELF_TEST_PEER_ID);
    assert_eq!(snapshot(), after);
}

#[test]
fn unrelated_replies_are_not_punch_results() {
    let mut request = RendezvousMessage::new();
    request.set_punch_hole_request(Default::default());
    for msg in [
        request,
        RendezvousMessage::new(),
        failure(punch_hole_response::Failure::LICENSE_OVERUSE),
    ] {
        assert_eq!(outcome(&msg), None);
    }
}

/// A gauge, not a counter: the exposition shows the count handed over last,
/// even when it is lower than the one before.
#[test]
fn peers_online_shows_the_last_count() {
    set_peers_online(7);
    assert!(build_metrics().contains("rustdesk_hbbs_peers_online 7\n"));
    set_peers_online(0);
    assert!(build_metrics().contains("rustdesk_hbbs_peers_online 0\n"));
}

#[test]
fn exposition_is_complete_and_label_disciplined() {
    let body = build_metrics();
    assert!(body.ends_with('\n') && !body.ends_with("\n\n"));
    for (name, kind) in [
        ("rustdesk_build_info", "gauge"),
        ("rustdesk_hbbs_online_requests_total", "counter"),
        ("rustdesk_hbbs_peers_online", "gauge"),
        ("rustdesk_hbbs_punch_requests_total", "counter"),
        ("rustdesk_hbbs_register_peer_total", "counter"),
        ("rustdesk_hbbs_register_pk_total", "counter"),
        ("rustdesk_hbbs_relay_requests_total", "counter"),
    ] {
        assert!(body.contains(&format!("# HELP {name} ")), "{name}");
        assert!(body.contains(&format!("# TYPE {name} {kind}\n")), "{name}");
    }
    // Metrics in name order.
    let names = body
        .lines()
        .filter_map(|line| line.strip_prefix("# TYPE "))
        .map(|line| line.split(' ').next().unwrap_or_default())
        .collect::<Vec<_>>();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted);

    let samples = body
        .lines()
        .filter(|line| line.starts_with("rustdesk_"))
        .collect::<Vec<_>>();
    // build_info, the gauge, four plain counters and the two labelled families.
    assert_eq!(samples.len(), 13);
    for line in &samples {
        // Exactly `<series> <value>`: no timestamp.
        assert!(line.split_whitespace().count() == 2, "{line}");
        for (key, value) in labels(line) {
            if key == "result" {
                assert!(RESULT_VALUES.contains(&value), "{line}");
            } else {
                assert!(key == "version", "{line}");
            }
        }
    }
    assert!(body.contains(&format!(
        "rustdesk_build_info{{version=\"{}\"}} 1",
        crate::version::VERSION
    )));
}

#[test]
fn documented_defaults_match_the_code() {
    assert_eq!(DEFAULT_METRICS_PORT, 21_121);
    assert_eq!(SELF_TEST_PEER_ID, "(:test_hbbs:)");
}
