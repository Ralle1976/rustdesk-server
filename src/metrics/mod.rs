//! The `rustdesk_hbbs_*` slice of the metrics endpoint (SPEC_WALL §2.4b,
//! DESIGN.md): process-wide counters and one gauge, with low-cardinality labels
//! only. No label ever carries a peer id, an address or key material.
#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicU64, Ordering};

use hbb_common::rendezvous_proto::{punch_hole_response, rendezvous_message, RendezvousMessage};

/// One above the relay's default metrics port, so the two defaults sit side by side.
const DEFAULT_METRICS_PORT: usize = 21_121;

/// Peer id of the built-in `test_hbbs` keep-alive loop, which registers once
/// per second on every server. Its registrations are not counted: otherwise
/// every server would report a steady registration rate without a single peer.
pub(crate) const SELF_TEST_PEER_ID: &str = "(:test_hbbs:)";

static REGISTER_PEER_TOTAL: AtomicU64 = AtomicU64::new(0);
static REGISTER_PK_TOTAL: AtomicU64 = AtomicU64::new(0);
static ONLINE_REQUESTS_TOTAL: AtomicU64 = AtomicU64::new(0);
static PEERS_ONLINE: AtomicU64 = AtomicU64::new(0);

/// Outcome of a punch-hole request, read off the reply hbbs sends.
#[derive(Clone, Copy)]
#[repr(usize)]
enum PunchResult {
    Punch,
    FetchLocalAddr,
    IdNotExist,
    Offline,
    LicenseMismatch,
}

impl PunchResult {
    /// Label set of this series, braces included.
    fn labels(self) -> &'static str {
        match self {
            Self::Punch => r#"{result="punch"}"#,
            Self::FetchLocalAddr => r#"{result="fetch_local_addr"}"#,
            Self::IdNotExist => r#"{result="id_not_exist"}"#,
            Self::Offline => r#"{result="offline"}"#,
            Self::LicenseMismatch => r#"{result="license_mismatch"}"#,
        }
    }
}

/// Outcome of a relay request.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum RelayResult {
    Forwarded,
    NotFound,
    InvalidUuid,
}

impl RelayResult {
    fn labels(self) -> &'static str {
        match self {
            Self::Forwarded => r#"{result="forwarded"}"#,
            Self::NotFound => r#"{result="not_found"}"#,
            Self::InvalidUuid => r#"{result="invalid_uuid"}"#,
        }
    }
}

/// Each variant in exposition order; it is also the index of its counter.
const PUNCH_RESULTS: [PunchResult; 5] = [
    PunchResult::Punch,
    PunchResult::FetchLocalAddr,
    PunchResult::IdNotExist,
    PunchResult::Offline,
    PunchResult::LicenseMismatch,
];
const RELAY_RESULTS: [RelayResult; 3] = [
    RelayResult::Forwarded,
    RelayResult::NotFound,
    RelayResult::InvalidUuid,
];
// A new variant has to be added to its table before it can be counted.
const _: () = assert!(PunchResult::LicenseMismatch as usize + 1 == PUNCH_RESULTS.len());
const _: () = assert!(RelayResult::InvalidUuid as usize + 1 == RELAY_RESULTS.len());

// A const is the only initializer that repeats in an array of atomics.
#[allow(clippy::declare_interior_mutable_const)]
const ZERO: AtomicU64 = AtomicU64::new(0);
static PUNCH_TOTAL: [AtomicU64; PUNCH_RESULTS.len()] = [ZERO; PUNCH_RESULTS.len()];
static RELAY_TOTAL: [AtomicU64; RELAY_RESULTS.len()] = [ZERO; RELAY_RESULTS.len()];

pub(crate) fn count_register_peer(id: &str) {
    if id != SELF_TEST_PEER_ID {
        REGISTER_PEER_TOTAL.fetch_add(1, Ordering::SeqCst);
    }
}

pub(crate) fn count_register_pk() {
    REGISTER_PK_TOTAL.fetch_add(1, Ordering::SeqCst);
}

/// `msg` is the reply to the punch-hole request; anything else is not counted.
pub(crate) fn count_punch_request(msg: &RendezvousMessage) {
    if let Some(result) = punch_result(msg) {
        PUNCH_TOTAL[result as usize].fetch_add(1, Ordering::SeqCst);
    }
}

pub(crate) fn count_relay_request(result: RelayResult) {
    RELAY_TOTAL[result as usize].fetch_add(1, Ordering::SeqCst);
}

pub(crate) fn count_online_request() {
    ONLINE_REQUESTS_TOTAL.fetch_add(1, Ordering::SeqCst);
}

/// The render step cannot reach the peer map, so hbbs hands over its latest
/// count of the online peers.
pub(crate) fn set_peers_online(count: usize) {
    PEERS_ONLINE.store(count as u64, Ordering::SeqCst);
}

fn punch_result(msg: &RendezvousMessage) -> Option<PunchResult> {
    match &msg.union {
        Some(rendezvous_message::Union::PunchHole(_)) => Some(PunchResult::Punch),
        Some(rendezvous_message::Union::FetchLocalAddr(_)) => Some(PunchResult::FetchLocalAddr),
        Some(rendezvous_message::Union::PunchHoleResponse(r)) => match r.failure.enum_value() {
            Ok(punch_hole_response::Failure::ID_NOT_EXIST) => Some(PunchResult::IdNotExist),
            Ok(punch_hole_response::Failure::OFFLINE) => Some(PunchResult::Offline),
            Ok(punch_hole_response::Failure::LICENSE_MISMATCH) => {
                Some(PunchResult::LicenseMismatch)
            }
            // LICENSE_OVERUSE is defined by the protocol but never sent by hbbs.
            _ => None,
        },
        _ => None,
    }
}

/// Starts the hbbs metrics endpoint: loopback-only on `HBBS_METRICS_PORT`
/// (default 21121, `0` disables it), `HBBS_METRICS_BIND` overrides the address.
pub(crate) async fn start_listener() {
    crate::metrics_listener::start(
        "HBBS_METRICS_PORT",
        DEFAULT_METRICS_PORT,
        "HBBS_METRICS_BIND",
        "hbbs",
        || async { build_metrics() },
    )
    .await;
}

/// HELP/TYPE plus one sample per `(label set, value)`, text format 0.0.4.
fn write_metric(out: &mut String, name: &str, kind: &str, help: &str, samples: &[(&str, u64)]) {
    use std::fmt::Write;
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
    for (labels, value) in samples {
        let _ = writeln!(out, "{name}{labels} {value}");
    }
}

/// One exposition block in text format 0.0.4: metrics in name order, label
/// values in declaration order, final LF, no timestamps and no
/// identity-bearing labels (DESIGN.md).
fn build_metrics() -> String {
    use std::fmt::Write;
    let load = |total: &AtomicU64| total.load(Ordering::SeqCst);
    let punch = PUNCH_RESULTS
        .iter()
        .enumerate()
        .map(|(i, result)| (result.labels(), load(&PUNCH_TOTAL[i])))
        .collect::<Vec<_>>();
    let relay = RELAY_RESULTS
        .iter()
        .enumerate()
        .map(|(i, result)| (result.labels(), load(&RELAY_TOTAL[i])))
        .collect::<Vec<_>>();
    let mut out = String::new();
    let _ = writeln!(out, "# HELP rustdesk_build_info Build information.");
    let _ = writeln!(out, "# TYPE rustdesk_build_info gauge");
    let _ = writeln!(
        out,
        "rustdesk_build_info{{version=\"{}\"}} 1",
        escape_label(crate::version::VERSION)
    );
    write_metric(
        &mut out,
        "rustdesk_hbbs_online_requests_total",
        "counter",
        "Online-status lookups received.",
        &[("", load(&ONLINE_REQUESTS_TOTAL))],
    );
    write_metric(
        &mut out,
        "rustdesk_hbbs_peers_online",
        "gauge",
        "Peers whose last registration is within the registration timeout; the built-in keep-alive peer is excluded.",
        &[("", load(&PEERS_ONLINE))],
    );
    write_metric(
        &mut out,
        "rustdesk_hbbs_punch_requests_total",
        "counter",
        "Punch-hole requests by the outcome of the reply.",
        &punch,
    );
    write_metric(
        &mut out,
        "rustdesk_hbbs_register_peer_total",
        "counter",
        "Peer registrations received over UDP.",
        &[("", load(&REGISTER_PEER_TOTAL))],
    );
    write_metric(
        &mut out,
        "rustdesk_hbbs_register_pk_total",
        "counter",
        "Key registration requests received.",
        &[("", load(&REGISTER_PK_TOTAL))],
    );
    write_metric(
        &mut out,
        "rustdesk_hbbs_relay_requests_total",
        "counter",
        "Relay requests by their outcome.",
        &relay,
    );
    out
}

fn escape_label(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out
}
