use async_speed_limit::Limiter;
use async_trait::async_trait;
use hbb_common::{
    allow_err,
    bytes::{Bytes, BytesMut},
    futures_util::{sink::SinkExt, stream::StreamExt},
    log,
    protobuf::Message as _,
    rendezvous_proto::*,
    sleep,
    tcp::FramedStream,
    timeout,
    tokio::{
        self,
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        sync::{watch, Mutex, RwLock},
        time::{interval, Duration},
    },
    ResultType,
};
use sodiumoxide::crypto::sign;
use crate::audit_sink::{self, AuditRecord};
use crate::waiting_legs;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::prelude::*,
    io::Error,
    net::{IpAddr, SocketAddr},
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    sync::Arc,
};

type Usage = (usize, usize, usize, usize);
/// The address is kept so the console `sessions` view can list an unpaired leg
/// before its counterpart arrives. The string is the client ID the leg
/// announced (`RequestRelay.id`): the pair-up quota gate joins it with the
/// pairing leg's ID (SPEC_WALL §2.2).
type WaitingPeer = (Arc<()>, SocketAddr, Box<dyn StreamTrait>, String);

/// A paired relay session as the console `sessions` view reports it: both leg
/// addresses and the moment the pair opened. Traffic numbers stay in USAGE,
/// joined on the pairing leg's `ip:port` (`a` — the second leg to arrive,
/// whose request found the parked partner in `b`).
///
/// `cancel` lets the loopback console close the session without a restart. A
/// sender clone stays in `make_pair_`, so `changed()` never reports a closed
/// channel even when a reused pair id replaces the map entry.
///
/// `id_a` / `id_b` are the two announced client IDs stored at pair-up, so an
/// owned pair-down decrements exactly what pair-up incremented and appends
/// exactly one history entry, even across pair-id reuse (SPEC_WALL §2.2). A
/// pair whose entry was replaced still releases its own slots in
/// `finish_pair`.
#[derive(Clone)]
struct SessionInfo {
    start: std::time::Instant,
    a: SocketAddr,
    b: SocketAddr,
    cancel: watch::Sender<bool>,
    id_a: String,
    id_b: String,
}

/// How a relay session ended (SPEC_WALL §2.2 end contract). The loop must
/// classify leg receive errors as `error`, not as a clean close.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EndReason {
    Closed,
    Killed,
    Error,
}

impl EndReason {
    fn as_str(self) -> &'static str {
        match self {
            EndReason::Closed => "closed",
            EndReason::Killed => "killed",
            EndReason::Error => "error",
        }
    }
}

/// Final numbers and classified end reason a relay task hands to its teardown.
/// `USAGE` alone would lose the tail (it is written only on ≥1s ticks), so the
/// teardown takes these totals instead (SPEC_WALL §2.2).
struct RelayEnd {
    total_bits: u64,
    elapsed_secs: u64,
    reason: EndReason,
}

/// One finished session in the in-memory history ring (SPEC_WALL §2.1).
#[derive(Clone)]
struct HistoryEntry {
    uuid: String,
    a: SocketAddr,
    b: SocketAddr,
    id_a: String,
    id_b: String,
    elapsed_secs: u64,
    total_bits: u64,
    reason: EndReason,
}

/// The USAGE map is keyed by `<ip>:<port>` in exactly this format, so every
/// lookup builds its key the same way — a `SocketAddr`'s Display would wrap
/// IPv6 in brackets and break the join for IPv6 and IPv4-mapped legs.
fn usage_id(addr: &SocketAddr) -> String {
    format!("{}:{}", addr.ip(), addr.port())
}

lazy_static::lazy_static! {
    static ref PEERS: Mutex<HashMap<String, WaitingPeer>> = Default::default();
    static ref USAGE: RwLock<HashMap<String, Usage>> = Default::default();
    static ref SESSIONS: RwLock<HashMap<String, SessionInfo>> = Default::default();
    static ref BLACKLIST: RwLock<HashSet<String>> = Default::default();
    static ref BLOCKLIST: RwLock<HashSet<String>> = Default::default();
    /// Live pair count per announced client ID; maintained at pair-up/pair-down
    /// (SPEC_WALL §2.1).
    static ref ACTIVE_PER_ID: RwLock<HashMap<String, usize>> = Default::default();
    /// The last denial state each pair id was warned about, so a retry storm of
    /// one pair id stays one log line until its denying state changes
    /// (SPEC_WALL §3).
    static ref DENIAL_WARNS: Mutex<HashMap<String, String>> = Default::default();
    /// Finished sessions, newest first, capacity-capped by HISTORY_CAPACITY
    /// (SPEC_WALL §2.1). Memory-only by design.
    static ref HISTORY: RwLock<VecDeque<HistoryEntry>> = Default::default();
}

/// Default for the history ring; the stage-1 decision pinned it at 512.
const DEFAULT_HISTORY_CAPACITY: usize = 512;
/// Default metrics port; loopback-only unless METRICS_BIND says otherwise.
const DEFAULT_METRICS_PORT: usize = 21120;
/// Default health port; loopback-only unless HEALTH_BIND says otherwise.
const DEFAULT_HEALTH_PORT: usize = 21122;

/// Concurrent-pair cap per announced client ID; `0` disables the quota gate
/// and keeps pair-ups upstream-unchanged (SPEC_WALL §2.1).
static MAX_SESSIONS_PER_ID: AtomicUsize = AtomicUsize::new(0);
/// History ring capacity; `0` disables recording. Overwritten once at start-up
/// from the environment (SPEC_WALL §2.1).
static HISTORY_CAPACITY: AtomicUsize = AtomicUsize::new(DEFAULT_HISTORY_CAPACITY);
/// Drain mode: while set, no new waiting legs and no new pairs (SPEC_WALL §2.2).
static DRAINING: AtomicBool = AtomicBool::new(false);
/// Lifetime pair-ups, for the metrics endpoint (SPEC_WALL §2.1/§2.4).
static SESSIONS_TOTAL: AtomicU64 = AtomicU64::new(0);
/// Pair-ups the quota gate refused, for `denied_total{reason="quota"}`.
static SESSIONS_DENIED_QUOTA: AtomicU64 = AtomicU64::new(0);
/// Legs/pairs the drain gate refused, for `denied_total{reason="drain"}`.
static SESSIONS_DENIED_DRAIN: AtomicU64 = AtomicU64::new(0);
/// Legs the pair-id gate refused, for `denied_total{reason="in_use"}`.
static SESSIONS_DENIED_IN_USE: AtomicU64 = AtomicU64::new(0);
/// Lifetime relayed bits, fed from relay-task deltas plus the final total
/// (SPEC_WALL §2.4) so a teardown can neither lose the tail nor double count.
static RELAYED_BITS_TOTAL: AtomicU64 = AtomicU64::new(0);
// Only the relay request that opens a pair is a framed message of ours; pairing lifts this
// for a leg that stays framed.
const MAX_RELAY_REQUEST_LEN: usize = 128 << 10;
/// An announced ID becomes a quota key only within this bound (SPEC_WALL §2.2
/// normalization): never truncated, never routed to a sentinel bucket.
const QUOTA_KEY_MAX_BYTES: usize = 512;
/// Cap for the denial-warn fingerprint map, so unique pair ids in a hostile
/// storm cannot grow it without bound. Clearing it only costs extra warn
/// lines, never accounting correctness.
const DENIAL_WARN_MAP_CAP: usize = 1024;
static DOWNGRADE_THRESHOLD_100: AtomicUsize = AtomicUsize::new(66); // 0.66
static DOWNGRADE_START_CHECK: AtomicUsize = AtomicUsize::new(1_800_000); // in ms
static LIMIT_SPEED: AtomicUsize = AtomicUsize::new(32 * 1024 * 1024); // in bit/s
static TOTAL_BANDWIDTH: AtomicUsize = AtomicUsize::new(1024 * 1024 * 1024); // in bit/s
static SINGLE_BANDWIDTH: AtomicUsize = AtomicUsize::new(128 * 1024 * 1024); // in bit/s
// Fixed at the handshake, so it is sized for the session a websocket leg carries once paired.
const WS_BUFFER_SIZE: usize = 64 << 10;
// tungstenite's defaults, so lifting the bound restores the transport rather than widening it.
const WS_DEFAULT_MAX_MESSAGE_SIZE: usize = 64 << 20;
const WS_DEFAULT_MAX_FRAME_SIZE: usize = 16 << 20;
// Self-pairing must not turn a framed leg into an unbounded allocation channel, so a
// paired leg keeps the message bound its websocket counterpart would have anyway.
const MAX_RELAY_SESSION_LEN: usize = WS_DEFAULT_MAX_MESSAGE_SIZE;
const BLACKLIST_FILE: &str = "blacklist.txt";
const BLOCKLIST_FILE: &str = "blocklist.txt";

/// Websocket listeners always sit two ports above the relay port, so a port
/// near the end of the range has to be rejected instead of wrapping to a
/// privileged one.
fn websocket_port(port: u16) -> ResultType<u16> {
    port.checked_add(2).ok_or_else(|| {
        hbb_common::anyhow::anyhow!("Invalid port: {port} must be at most {}", u16::MAX - 2)
    })
}

#[tokio::main(flavor = "multi_thread")]
pub async fn start_with_bind(
    bind_addr: Option<IpAddr>,
    port: &str,
    key: &str,
) -> ResultType<()> {
    let key = get_server_sk(key)?;
    crate::common::load_from_env();
    // The Wave 5 guardrail knobs are parsed once at start-up (SPEC_WALL §2.1):
    // an io_loop restart must not reset a live console override.
    MAX_SESSIONS_PER_ID.store(env_capacity("MAX_SESSIONS_PER_ID", 0), Ordering::SeqCst);
    HISTORY_CAPACITY.store(
        env_capacity("HISTORY_CAPACITY", DEFAULT_HISTORY_CAPACITY),
        Ordering::SeqCst,
    );
    waiting_legs::load_from_env();
    // The audit sink is start-up config too (Wave 6): unset keeps the relay
    // memory-only, and a set AUDIT_SINK_REDACT without a file is a
    // misconfiguration that must not fail silently.
    match audit_sink::from_env() {
        Some(sink) => audit_sink::init(Some(sink)),
        None => audit_sink::warn_misconfigured_env(),
    }
    start_metrics_listener().await;
    start_health_listener().await;
    if let Ok(mut file) = std::fs::File::open(BLACKLIST_FILE) {
        let mut contents = String::new();
        if file.read_to_string(&mut contents).is_ok() {
            for x in contents.split('\n') {
                if let Some(ip) = x.trim().split(' ').next() {
                    BLACKLIST.write().await.insert(ip.to_owned());
                }
            }
        }
    }
    log::info!(
        "#blacklist({}): {}",
        BLACKLIST_FILE,
        BLACKLIST.read().await.len()
    );
    if let Ok(mut file) = std::fs::File::open(BLOCKLIST_FILE) {
        let mut contents = String::new();
        if file.read_to_string(&mut contents).is_ok() {
            for x in contents.split('\n') {
                if let Some(ip) = x.trim().split(' ').next() {
                    BLOCKLIST.write().await.insert(ip.to_owned());
                }
            }
        }
    }
    log::info!(
        "#blocklist({}): {}",
        BLOCKLIST_FILE,
        BLOCKLIST.read().await.len()
    );
    let port: u16 = port.parse()?;
    log::info!("Listening on tcp :{}", port);
    let port2 = websocket_port(port)?;
    log::info!("Listening on websocket :{}", port2);
    let main_task = async move {
        loop {
            log::info!("Start");
            io_loop(
                crate::common::listen_tcp(bind_addr, port).await?,
                crate::common::listen_tcp(bind_addr, port2).await?,
                crate::common::listen_console(bind_addr, port).await?,
                &key,
            )
            .await;
        }
    };
    let listen_signal = crate::common::listen_signal();
    tokio::select!(
        res = main_task => res,
        res = listen_signal => res,
    )
}

fn check_params() {
    let tmp = crate::common::get_arg("DOWNGRADE_THRESHOLD")
        .parse::<f64>()
        .unwrap_or(0.);
    if tmp > 0. {
        DOWNGRADE_THRESHOLD_100.store((tmp * 100.) as _, Ordering::SeqCst);
    }
    log::info!(
        "DOWNGRADE_THRESHOLD: {}",
        DOWNGRADE_THRESHOLD_100.load(Ordering::SeqCst) as f64 / 100.
    );
    let tmp = crate::common::get_arg("DOWNGRADE_START_CHECK")
        .parse::<usize>()
        .unwrap_or(0);
    if tmp > 0 {
        DOWNGRADE_START_CHECK.store(tmp * 1000, Ordering::SeqCst);
    }
    log::info!(
        "DOWNGRADE_START_CHECK: {}s",
        DOWNGRADE_START_CHECK.load(Ordering::SeqCst) / 1000
    );
    let tmp = crate::common::get_arg("LIMIT_SPEED")
        .parse::<f64>()
        .unwrap_or(0.);
    if tmp > 0. {
        LIMIT_SPEED.store((tmp * 1024. * 1024.) as usize, Ordering::SeqCst);
    }
    log::info!(
        "LIMIT_SPEED: {}Mb/s",
        LIMIT_SPEED.load(Ordering::SeqCst) as f64 / 1024. / 1024.
    );
    let tmp = crate::common::get_arg("TOTAL_BANDWIDTH")
        .parse::<f64>()
        .unwrap_or(0.);
    if tmp > 0. {
        TOTAL_BANDWIDTH.store((tmp * 1024. * 1024.) as usize, Ordering::SeqCst);
    }

    log::info!(
        "TOTAL_BANDWIDTH: {}Mb/s",
        TOTAL_BANDWIDTH.load(Ordering::SeqCst) as f64 / 1024. / 1024.
    );
    let tmp = crate::common::get_arg("SINGLE_BANDWIDTH")
        .parse::<f64>()
        .unwrap_or(0.);
    if tmp > 0. {
        SINGLE_BANDWIDTH.store((tmp * 1024. * 1024.) as usize, Ordering::SeqCst);
    }
    log::info!(
        "SINGLE_BANDWIDTH: {}Mb/s",
        SINGLE_BANDWIDTH.load(Ordering::SeqCst) as f64 / 1024. / 1024.
    )
}

/// Parses one bounded numeric env knob once at start-up (SPEC_WALL §2.1):
/// unset keeps the default silently, an invalid or out-of-range value falls
/// back to the documented default with exactly one warn line.
fn env_capacity(name: &str, default: usize) -> usize {
    match crate::common::get_arg_opt(name) {
        None => default,
        Some(raw) => match raw.parse::<usize>() {
            Ok(v) if v <= 65535 => v,
            _ => {
                log::warn!("Invalid {name}={raw}, falling back to the default {default}");
                default
            }
        },
    }
}

/// Quota keys are attacker-chosen text (SPEC_WALL §3): opaque, bounded, never
/// parsed, never truncated. An announced ID over the bound refuses the pair
/// instead of being truncated (collides distinct clients) or bucketed (quota
/// bypass). An empty announced ID is no identity at all, not an abusive one:
/// the first-party controlled leg announces none (upstream sends
/// `RequestRelay { licence_key, uuid, ..Default::default() }`), so it is no
/// quota key and must never refuse the pair.
fn quota_key_within_bound(id: &str) -> bool {
    id.len() <= QUOTA_KEY_MAX_BYTES
}

/// An announced ID the client did not send reads as `-` in the history line.
/// The first-party controlled leg announces none, so an empty field would
/// otherwise look like a broken column.
fn display_announced_id(id: &str) -> String {
    if id.is_empty() {
        "-".to_owned()
    } else {
        display_id(id)
    }
}

/// Escapes control characters and the escape character itself before an
/// attacker-chosen ID is printed, so a client cannot forge extra reply lines
/// or embed terminal control sequences (SPEC_WALL §3: never trusted).
fn display_id(id: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(id.len());
    for ch in id.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// Why `admit_pair` refused a pair (SPEC_WALL §2.2 gate order: drain first).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DenyReason {
    Drain,
    Quota,
}

/// Result of the pair-up gate.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Admission {
    Admitted,
    Denied(DenyReason),
}

/// Pair-up gate and admission accounting in one critical section (SPEC_WALL
/// §2.2): the parked leg is already removed from `PEERS`, so a refused pair
/// closes both legs when the caller drops them. Check and increment run under
/// the same write guard, so a concurrent pair-up announcing the same ID cannot
/// slip between them. No history is recorded for a refused pair.
async fn admit_pair(pair_ids: &[String]) -> Admission {
    let mut active = ACTIVE_PER_ID.write().await;
    if DRAINING.load(Ordering::SeqCst) {
        SESSIONS_DENIED_DRAIN.fetch_add(1, Ordering::SeqCst);
        return Admission::Denied(DenyReason::Drain);
    }
    let cap = MAX_SESSIONS_PER_ID.load(Ordering::SeqCst);
    let mut tracked: Vec<&str> = Vec::with_capacity(pair_ids.len());
    for id in pair_ids {
        // An empty announced ID is no identity, not an abusive one: it is no
        // quota key, so it neither counts nor refuses the pair.
        if id.is_empty() {
            continue;
        }
        if !quota_key_within_bound(id) || (cap > 0 && active.get(id).copied().unwrap_or(0) >= cap) {
            SESSIONS_DENIED_QUOTA.fetch_add(1, Ordering::SeqCst);
            return Admission::Denied(DenyReason::Quota);
        }
        // Both legs may announce the same ID: one slot, one increment (Q7).
        if !tracked.contains(&id.as_str()) {
            tracked.push(id.as_str());
        }
    }
    for id in tracked {
        *active.entry(id.to_owned()).or_insert(0) += 1;
    }
    SESSIONS_TOTAL.fetch_add(1, Ordering::SeqCst);
    Admission::Admitted
}

/// One warn per pair id per denying state (SPEC_WALL §3): a retry storm of the
/// same pair id must not flood the log. The fingerprint changes when the
/// denying state changes, so a renewed denial warns again. Returns whether a
/// warn is due (the caller writes the line).
async fn warn_denial_once(pair: &str, fingerprint: &str) -> bool {
    let mut warns = DENIAL_WARNS.lock().await;
    if warns.len() >= DENIAL_WARN_MAP_CAP {
        warns.clear();
    }
    if warns.get(pair) == Some(&fingerprint.to_owned()) {
        return false;
    }
    warns.insert(pair.to_owned(), fingerprint.to_owned());
    true
}

/// Releases the slots a pair-up took: each distinct stored announced ID drops
/// exactly one count; a count reaching zero leaves the registry, so `quota`
/// stops listing the ID (Q4).
async fn release_pair_ids(ids: &[String]) {
    let mut active = ACTIVE_PER_ID.write().await;
    let mut released: Vec<&str> = Vec::new();
    for id in ids {
        // Only a counted key is released: an empty announced ID was never a
        // quota key (admit_pair skips it), so it has no slot to release.
        if id.is_empty() {
            continue;
        }
        if released.contains(&id.as_str()) {
            continue;
        }
        released.push(id.as_str());
        if let Some(count) = active.get_mut(id) {
            if *count <= 1 {
                active.remove(id);
            } else {
                *count -= 1;
            }
        }
    }
}

/// Runs the single teardown path for one finished pair (SPEC_WALL §2.2). The
/// registry entry and the history entry are ownership-checked: the pair-id gate
/// keeps a live id from being re-paired, and a teardown that still finds a
/// foreign entry under its id must not remove or account for it. The slots
/// this pair-up took are released either way: from the stored pair's own IDs
/// while the entry is ours, otherwise from the IDs this pair announced at
/// admission — exactly what its pair-up incremented (Q13).
async fn finish_pair(
    uuid: &str,
    a: SocketAddr,
    b: SocketAddr,
    pair_a: &str,
    pair_b: &str,
    end: RelayEnd,
) {
    let owned = {
        let mut sessions = SESSIONS.write().await;
        match sessions
            .get(uuid)
            .filter(|stored| stored.a == a && stored.b == b)
        {
            Some(stored) => {
                let ids = (stored.id_a.clone(), stored.id_b.clone());
                sessions.remove(uuid);
                Some(ids)
            }
            None => None,
        }
    };
    match owned {
        Some((id_a, id_b)) => {
            release_pair_ids(&[id_a.clone(), id_b.clone()]).await;
            let entry = HistoryEntry {
                uuid: uuid.to_owned(),
                a,
                b,
                id_a,
                id_b,
                elapsed_secs: end.elapsed_secs,
                total_bits: end.total_bits,
                reason: end.reason,
            };
            audit_sink::record(&AuditRecord {
                uuid: &entry.uuid,
                a: entry.a,
                b: entry.b,
                id_a: &entry.id_a,
                id_b: &entry.id_b,
                duration_secs: entry.elapsed_secs,
                bytes: entry.total_bits / 8,
                reason: end.reason.as_str(),
                superseded: false,
            });
            record_history(entry).await;
        }
        // The entry under this id is not ours. The pair-id gate makes this
        // unreachable today; the teardown stays ownership-checked anyway: the
        // ended pair still releases its own slots, but never the other pair's.
        // The audit trail keeps the truth (`superseded: true`): the memory ring
        // skips the entry, but a persistent trail must not be selectively
        // erasable by a same-pair-id race.
        None => {
            release_pair_ids(&[pair_a.to_owned(), pair_b.to_owned()]).await;
            audit_sink::record(&AuditRecord {
                uuid,
                a,
                b,
                id_a: pair_a,
                id_b: pair_b,
                duration_secs: end.elapsed_secs,
                bytes: end.total_bits / 8,
                reason: end.reason.as_str(),
                superseded: true,
            });
        }
    }
}

/// The bare/setter console reply for `quota`: configured cap plus the top 20
/// IDs by live pair count (SPEC_WALL §2.3).
async fn quota_view(cap: usize) -> String {
    use std::fmt::Write;
    let mut res = format!("cap: {cap}\n");
    let mut ranked: Vec<(String, usize)> = ACTIVE_PER_ID
        .read()
        .await
        .iter()
        .map(|(id, count)| (id.clone(), *count))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (id, count) in ranked.iter().take(20) {
        let _ = writeln!(res, "{}: {count}", display_id(id));
    }
    res
}

/// The `waitcap [legs]` reply: the cap in force and the legs waiting under
/// it. `0` as the cap means unlimited.
async fn waitcap_view() -> String {
    format!(
        "waiting cap: {}\nwaiting legs: {}\n",
        waiting_legs::cap(),
        PEERS.lock().await.len()
    )
}

/// Drain mode is process-local; the health surface publishes the same state,
/// so a readiness probe sees that the relay takes no new sessions (SPEC_WALL
/// §8.3).
fn set_draining(draining: bool) {
    DRAINING.store(draining, Ordering::SeqCst);
    crate::health_listener::set_ready(!draining);
}

/// Appends one finished session to the ring, newest first, evicting the oldest
/// beyond the capacity (SPEC_WALL §2.1/§2.3).
async fn record_history(entry: HistoryEntry) {
    let capacity = HISTORY_CAPACITY.load(Ordering::SeqCst);
    if capacity == 0 {
        return;
    }
    let mut history = HISTORY.write().await;
    history.push_front(entry);
    while history.len() > capacity {
        history.pop_back();
    }
}

/// The `history [n]` reply: newest first, one line per entry, `n` capped by
/// what the ring holds. The line is a superset of the `sessions` shape
/// (DESIGN.md): `uuid: a <-> b, Ns X.XXMB, reason, id_a <-> id_b`.
async fn history_view(limit: usize) -> String {
    use std::fmt::Write;
    let history = HISTORY.read().await;
    let mut res = String::new();
    for entry in history.iter().take(limit) {
        let _ = writeln!(
            res,
            "{}: {} <-> {}, {}s {:.2}MB, {}, {} <-> {}",
            display_id(&entry.uuid),
            entry.a,
            entry.b,
            entry.elapsed_secs,
            entry.total_bits as f64 / 1024. / 1024. / 8.,
            entry.reason.as_str(),
            display_announced_id(&entry.id_a),
            display_announced_id(&entry.id_b)
        );
    }
    res
}

/// Starts the metrics listener described in SPEC_WALL §2.4 on the transport
/// shared with hbbs. A bind failure is fail-soft: an auxiliary surface must
/// never take the relay down.
async fn start_metrics_listener() {
    crate::metrics_listener::start(
        "METRICS_PORT",
        DEFAULT_METRICS_PORT,
        "METRICS_BIND",
        "the relay",
        || async { build_metrics().await },
    )
    .await;
}

/// Starts the health listener described in SPEC_WALL §8.3. It is a listener
/// of its own: the readiness routes must stay reachable even when the
/// metrics endpoint is switched off.
async fn start_health_listener() {
    crate::health_listener::start(
        "HEALTH_PORT",
        DEFAULT_HEALTH_PORT,
        "HEALTH_BIND",
        "the relay",
    )
    .await;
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

/// One exposition block in text format 0.0.4: HELP/TYPE per metric, fixed
/// declaration order, final LF, no timestamps and no identity-bearing labels
/// (SPEC_WALL §2.4).
async fn build_metrics() -> String {
    use std::fmt::Write;
    let sessions_active = SESSIONS.read().await.len();
    let sessions_waiting = PEERS.lock().await.len();
    let history_entries = HISTORY.read().await.len();
    let sessions_total = SESSIONS_TOTAL.load(Ordering::SeqCst);
    let denied_quota = SESSIONS_DENIED_QUOTA.load(Ordering::SeqCst);
    let denied_drain = SESSIONS_DENIED_DRAIN.load(Ordering::SeqCst);
    let denied_in_use = SESSIONS_DENIED_IN_USE.load(Ordering::SeqCst);
    let denied_wait_cap = waiting_legs::denials();
    let bytes_total = RELAYED_BITS_TOTAL.load(Ordering::SeqCst) / 8;
    let drain_active = u8::from(DRAINING.load(Ordering::SeqCst));
    let mut res = String::new();
    let _ = writeln!(res, "# HELP rustdesk_relay_sessions_active Active relay sessions (paired legs).");
    let _ = writeln!(res, "# TYPE rustdesk_relay_sessions_active gauge");
    let _ = writeln!(res, "rustdesk_relay_sessions_active {sessions_active}");
    let _ = writeln!(res, "# HELP rustdesk_relay_sessions_waiting Legs waiting for their counterpart.");
    let _ = writeln!(res, "# TYPE rustdesk_relay_sessions_waiting gauge");
    let _ = writeln!(res, "rustdesk_relay_sessions_waiting {sessions_waiting}");
    let _ = writeln!(res, "# HELP rustdesk_relay_sessions_total Lifetime relay pair-ups.");
    let _ = writeln!(res, "# TYPE rustdesk_relay_sessions_total counter");
    let _ = writeln!(res, "rustdesk_relay_sessions_total {sessions_total}");
    let _ = writeln!(res, "# HELP rustdesk_relay_sessions_denied_total Pair-ups and waiting legs refused by a relay gate, by reason.");
    let _ = writeln!(res, "# TYPE rustdesk_relay_sessions_denied_total counter");
    let _ = writeln!(
        res,
        "rustdesk_relay_sessions_denied_total{{reason=\"quota\"}} {denied_quota}"
    );
    let _ = writeln!(
        res,
        "rustdesk_relay_sessions_denied_total{{reason=\"drain\"}} {denied_drain}"
    );
    let _ = writeln!(
        res,
        "rustdesk_relay_sessions_denied_total{{reason=\"in_use\"}} {denied_in_use}"
    );
    let _ = writeln!(
        res,
        "rustdesk_relay_sessions_denied_total{{reason=\"wait_cap\"}} {denied_wait_cap}"
    );
    let _ = writeln!(res, "# HELP rustdesk_relay_bytes_total Lifetime relayed bytes.");
    let _ = writeln!(res, "# TYPE rustdesk_relay_bytes_total counter");
    let _ = writeln!(res, "rustdesk_relay_bytes_total {bytes_total}");
    let _ = writeln!(res, "# HELP rustdesk_relay_history_entries Finished sessions in the history ring.");
    let _ = writeln!(res, "# TYPE rustdesk_relay_history_entries gauge");
    let _ = writeln!(res, "rustdesk_relay_history_entries {history_entries}");
    let _ = writeln!(res, "# HELP rustdesk_relay_drain_active 1 while drain mode is on.");
    let _ = writeln!(res, "# TYPE rustdesk_relay_drain_active gauge");
    let _ = writeln!(res, "rustdesk_relay_drain_active {drain_active}");
    let _ = writeln!(res, "# HELP rustdesk_build_info Build information.");
    let _ = writeln!(res, "# TYPE rustdesk_build_info gauge");
    let _ = writeln!(
        res,
        "rustdesk_build_info{{version=\"{}\"}} 1",
        escape_label(crate::version::VERSION)
    );
    res
}

async fn check_cmd(cmd: &str, limiter: Limiter) -> String {
    use std::fmt::Write;

    let mut res = "".to_owned();
    let mut fds = cmd.trim().split(' ');
    match fds.next() {
        Some("h") => {
            res = [
                "blacklist-add(ba) <ip>",
                "blacklist-remove(br) <ip>",
                "blacklist(b) <ip>",
                "blocklist-add(Ba) <ip>",
                "blocklist-remove(Br) <ip>",
                "blocklist(B) <ip>",
                "downgrade-threshold(dt) [value]",
                "downgrade-start-check(t) [value(second)]",
                "limit-speed(ls) [value(Mb/s)]",
                "total-bandwidth(tb) [value(Mb/s)]",
                "single-bandwidth(sb) [value(Mb/s)]",
                "usage(u)",
                "sessions(s)",
                "kill(k) <uuid>",
                "quota(q) [pairs-per-id]",
                "drain(d) [on|off]",
                "history(hy) [n|clear]",
                "waitcap(wc) [legs]",
            ]
            .join("\n")
                + "\n"
        }
        Some("blacklist-add" | "ba") => {
            if let Some(ip) = fds.next() {
                for ip in ip.split('|') {
                    BLACKLIST.write().await.insert(ip.to_owned());
                }
            }
        }
        Some("blacklist-remove" | "br") => {
            if let Some(ip) = fds.next() {
                if ip == "all" {
                    BLACKLIST.write().await.clear();
                } else {
                    for ip in ip.split('|') {
                        BLACKLIST.write().await.remove(ip);
                    }
                }
            }
        }
        Some("blacklist" | "b") => {
            if let Some(ip) = fds.next() {
                res = format!("{}\n", BLACKLIST.read().await.get(ip).is_some());
            } else {
                for ip in BLACKLIST.read().await.clone().into_iter() {
                    let _ = writeln!(res, "{ip}");
                }
            }
        }
        Some("blocklist-add" | "Ba") => {
            if let Some(ip) = fds.next() {
                for ip in ip.split('|') {
                    BLOCKLIST.write().await.insert(ip.to_owned());
                }
            }
        }
        Some("blocklist-remove" | "Br") => {
            if let Some(ip) = fds.next() {
                if ip == "all" {
                    BLOCKLIST.write().await.clear();
                } else {
                    for ip in ip.split('|') {
                        BLOCKLIST.write().await.remove(ip);
                    }
                }
            }
        }
        Some("blocklist" | "B") => {
            if let Some(ip) = fds.next() {
                res = format!("{}\n", BLOCKLIST.read().await.get(ip).is_some());
            } else {
                for ip in BLOCKLIST.read().await.clone().into_iter() {
                    let _ = writeln!(res, "{ip}");
                }
            }
        }
        Some("downgrade-threshold" | "dt") => {
            if let Some(v) = fds.next() {
                if let Ok(v) = v.parse::<f64>() {
                    if v > 0. {
                        DOWNGRADE_THRESHOLD_100.store((v * 100.) as _, Ordering::SeqCst);
                    }
                }
            } else {
                res = format!(
                    "{}\n",
                    DOWNGRADE_THRESHOLD_100.load(Ordering::SeqCst) as f64 / 100.
                );
            }
        }
        Some("downgrade-start-check" | "t") => {
            if let Some(v) = fds.next() {
                if let Ok(v) = v.parse::<usize>() {
                    if v > 0 {
                        DOWNGRADE_START_CHECK.store(v * 1000, Ordering::SeqCst);
                    }
                }
            } else {
                res = format!("{}s\n", DOWNGRADE_START_CHECK.load(Ordering::SeqCst) / 1000);
            }
        }
        Some("limit-speed" | "ls") => {
            if let Some(v) = fds.next() {
                if let Ok(v) = v.parse::<f64>() {
                    if v > 0. {
                        LIMIT_SPEED.store((v * 1024. * 1024.) as _, Ordering::SeqCst);
                    }
                }
            } else {
                res = format!(
                    "{}Mb/s\n",
                    LIMIT_SPEED.load(Ordering::SeqCst) as f64 / 1024. / 1024.
                );
            }
        }
        Some("total-bandwidth" | "tb") => {
            if let Some(v) = fds.next() {
                if let Ok(v) = v.parse::<f64>() {
                    if v > 0. {
                        TOTAL_BANDWIDTH.store((v * 1024. * 1024.) as _, Ordering::SeqCst);
                        limiter.set_speed_limit(TOTAL_BANDWIDTH.load(Ordering::SeqCst) as _);
                    }
                }
            } else {
                res = format!(
                    "{}Mb/s\n",
                    TOTAL_BANDWIDTH.load(Ordering::SeqCst) as f64 / 1024. / 1024.
                );
            }
        }
        Some("single-bandwidth" | "sb") => {
            if let Some(v) = fds.next() {
                if let Ok(v) = v.parse::<f64>() {
                    if v > 0. {
                        SINGLE_BANDWIDTH.store((v * 1024. * 1024.) as _, Ordering::SeqCst);
                    }
                }
            } else {
                res = format!(
                    "{}Mb/s\n",
                    SINGLE_BANDWIDTH.load(Ordering::SeqCst) as f64 / 1024. / 1024.
                );
            }
        }
        Some("usage" | "u") => {
            let mut tmp: Vec<(String, Usage)> = USAGE
                .read()
                .await
                .iter()
                .map(|x| (x.0.clone(), *x.1))
                .collect();
            tmp.sort_by(|a, b| ((b.1).1).partial_cmp(&(a.1).1).unwrap());
            for (ip, (elapsed, total, highest, speed)) in tmp {
                if elapsed == 0 {
                    continue;
                }
                let _ = writeln!(
                    res,
                    "{}: {}s {:.2}MB {}kb/s {}kb/s {}kb/s",
                    ip,
                    elapsed / 1000,
                    total as f64 / 1024. / 1024. / 8.,
                    highest,
                    total / elapsed,
                    speed
                );
            }
        }
        Some("sessions" | "s") => {
            // Snapshot the maps one at a time: a read guard held across the
            // next lock acquisition would queue the console behind relay-tick
            // writers instead of returning promptly.
            let mut sessions: Vec<(String, SessionInfo)> = SESSIONS
                .read()
                .await
                .iter()
                .map(|(uuid, session)| (uuid.clone(), session.clone()))
                .collect();
            sessions.sort_by(|a, b| a.0.cmp(&b.0));
            let usage = USAGE.read().await.clone();
            for (uuid, session) in sessions {
                match usage.get(&usage_id(&session.a)) {
                    Some((_, total, _, speed)) => {
                        let _ = writeln!(
                            res,
                            "{}: {} <-> {}, {}s {:.2}MB {}kb/s",
                            display_id(&uuid),
                            session.a,
                            session.b,
                            session.start.elapsed().as_secs(),
                            *total as f64 / 1024. / 1024. / 8.,
                            speed
                        );
                    }
                    None => {
                        let _ = writeln!(
                            res,
                            "{}: {} <-> {}, {}s",
                            display_id(&uuid),
                            session.a,
                            session.b,
                            session.start.elapsed().as_secs()
                        );
                    }
                }
            }
            let mut waiting: Vec<(String, SocketAddr)> = PEERS
                .lock()
                .await
                .iter()
                .map(|(uuid, (_, addr, _, _))| (uuid.clone(), *addr))
                .collect();
            waiting.sort_by(|a, b| a.0.cmp(&b.0));
            for (uuid, addr) in waiting {
                let _ = writeln!(res, "{}: waiting from {}", display_id(&uuid), addr);
            }
        }
        Some("kill" | "k") => {
            if let Some(uuid) = fds.next() {
                res = kill_session(uuid).await;
            } else {
                res = "usage: kill <uuid>\n".to_owned();
            }
        }
        Some("quota" | "q") => {
            let cap = MAX_SESSIONS_PER_ID.load(Ordering::SeqCst);
            match fds.next() {
                None => res = quota_view(cap).await,
                Some(v) => match v.parse::<usize>() {
                    Ok(n) if n <= 65535 => {
                        MAX_SESSIONS_PER_ID.store(n, Ordering::SeqCst);
                        res = quota_view(n).await;
                    }
                    // Invalid or out of range answers the current state
                    // unchanged (fork definite-answer convention, Q6).
                    _ => res = quota_view(cap).await,
                },
            }
        }
        Some("drain" | "d") => {
            match fds.next() {
                Some("on") => set_draining(true),
                Some("off") => set_draining(false),
                // Anything else leaves the flag as it is and still answers the
                // current state (fork definite-answer convention, D7).
                _ => {}
            }
            res = format!(
                "DRAINING: {}\n",
                if DRAINING.load(Ordering::SeqCst) {
                    "on"
                } else {
                    "off"
                }
            );
        }
        Some("waitcap" | "wc") => {
            match fds.next() {
                Some(v) => match v.parse::<usize>() {
                    Ok(n) if n <= waiting_legs::MAX_CAP => {
                        waiting_legs::set_cap(n);
                        res = waitcap_view().await;
                    }
                    // Invalid or out of range answers the current state
                    // unchanged (fork definite-answer convention, Q6).
                    _ => res = waitcap_view().await,
                },
                None => res = waitcap_view().await,
            }
        }
        Some("history" | "hy") => {
            match fds.next() {
                // `clear` is checked before the numeric parse (SPEC_WALL §2.3).
                Some("clear") => {
                    HISTORY.write().await.clear();
                    res = "cleared\n".to_owned();
                }
                Some(n) => match n.parse::<usize>() {
                    Ok(n) if n <= 65535 => res = history_view(n).await,
                    // Non-numeric or out of range answers the bare query.
                    _ => res = history_view(20).await,
                },
                None => res = history_view(20).await,
            }
        }
        // A token that is no command gets a definite answer: an operator who
        // types `session` must not read silence as "no sessions". A connection
        // that sends nothing (a readiness probe) still gets nothing.
        Some(unknown) if !unknown.is_empty() => {
            res = format!("unknown command: {unknown}\n");
        }
        _ => {}
    }
    res
}

async fn io_loop(
    listener: TcpListener,
    listener2: TcpListener,
    listener_console: Option<TcpListener>,
    key: &str,
) {
    check_params();
    let limiter = <Limiter>::new(TOTAL_BANDWIDTH.load(Ordering::SeqCst) as _);
    loop {
        tokio::select! {
            res = listener.accept() => {
                match res {
                    Ok((stream, addr))  => {
                        stream.set_nodelay(true).ok();
                        handle_connection(stream, addr, &limiter, key, false).await;
                    }
                    Err(err) => {
                       log::error!("listener.accept failed: {}", err);
                       break;
                    }
                }
            }
            res = listener2.accept() => {
                match res {
                    Ok((stream, addr))  => {
                        stream.set_nodelay(true).ok();
                        handle_connection(stream, addr, &limiter, key, true).await;
                    }
                    Err(err) => {
                       log::error!("listener2.accept failed: {}", err);
                       break;
                    }
                }
            }
            res = crate::common::accept_or_pending(listener_console.as_ref()) => {
                match res {
                    Ok((stream, addr))  => {
                        stream.set_nodelay(true).ok();
                        handle_connection(stream, addr, &limiter, key, false).await;
                    }
                    Err(err) => {
                       log::error!("console listener.accept failed: {}", err);
                       break;
                    }
                }
            }
        }
    }
}

/// Accepts a relay connection and routes loopback console requests separately.
async fn handle_connection(
    stream: TcpStream,
    addr: SocketAddr,
    limiter: &Limiter,
    key: &str,
    ws: bool,
) {
    let ip = hbb_common::try_into_v4(addr).ip();
    if !ws && ip.is_loopback() {
        let limiter = limiter.clone();
        tokio::spawn(async move {
            let mut stream = stream;
            let mut buffer = [0; 1024];
            if let Ok(Ok(n)) = timeout(1000, stream.read(&mut buffer[..])).await {
                if let Ok(data) = std::str::from_utf8(&buffer[..n]) {
                    let res = check_cmd(data, limiter).await;
                    if let Err(err) = timeout(1000, stream.write_all(res.as_bytes()))
                        .await
                        .unwrap_or_else(|elapsed| Err(elapsed.into()))
                    {
                        log::warn!("Failed to send the console reply: {err}");
                    }
                }
            }
        });
        return;
    }
    let ip = ip.to_string();
    let reported = addr.ip().to_string();
    let listed = |list: &HashSet<String>| list.contains(&ip) || list.contains(&reported);
    if listed(&*BLOCKLIST.read().await) {
        log::info!("{} blocked", ip);
        return;
    }
    let key = key.to_owned();
    let limiter = limiter.clone();
    tokio::spawn(async move {
        allow_err!(make_pair(stream, addr, &key, limiter, ws).await);
    });
}

/// Prepares a TCP or WebSocket relay stream and begins pairing.
async fn make_pair(
    stream: TcpStream,
    mut addr: SocketAddr,
    key: &str,
    limiter: Limiter,
    ws: bool,
) -> ResultType<()> {
    if ws {
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
        let callback = |req: &Request, response: Response| {
            let headers = req.headers();
            // X-Real-IP / X-Forwarded-For are trusted as-is so that the real
            // client IP is preserved when the WebSocket port runs behind a
            // reverse proxy (WSS). They are NOT validated: anyone who can reach
            // this port directly can spoof an arbitrary IP, bypassing IP-based
            // rate limiting / blocking and corrupting logged IPs. Do not expose
            // the WebSocket port directly to untrusted networks; only the
            // reverse proxy, which overwrites these headers, should be able to
            // connect to it.
            // https://github.com/rustdesk/rustdesk-server/issues/634
            let real_ip = headers
                .get("X-Real-IP")
                .or_else(|| headers.get("X-Forwarded-For"))
                .and_then(|header_value| header_value.to_str().ok());
            if let Some(ip) = real_ip {
                if let Ok(ip) = ip.parse() {
                    addr = SocketAddr::new(ip, addr.port());
                }
            }
            Ok(response)
        };
        // The message bound is set in make_pair_, once the handshake is done.
        let ws_config = tungstenite::protocol::WebSocketConfig::default()
            .read_buffer_size(WS_BUFFER_SIZE)
            .write_buffer_size(WS_BUFFER_SIZE);
        let ws_stream = timeout(
            crate::common::handshake_timeout_ms(),
            tokio_tungstenite::accept_hdr_async_with_config(stream, callback, Some(ws_config)),
        )
        .await??;
        make_pair_(ws_stream, addr, key, limiter).await;
    } else {
        make_pair_(FramedStream::from(stream, addr), addr, key, limiter).await;
    }
    Ok(())
}

/// Waits for a leg's first application message. A raw leg keeps the 30s read
/// deadline; a websocket leg is pinged while it stays quiet, so an idle but
/// alive peer is not dropped (rustdesk-server#704) while a silent one still is.
async fn first_message(stream: &mut impl StreamTrait) -> Option<Result<BytesMut, Error>> {
    if !stream.is_ws() {
        return timeout(30_000, stream.recv()).await.ok().flatten();
    }
    let mut liveness = crate::common::Liveness::new();
    loop {
        let received = tokio::select! {
            res = stream.recv() => Some(res),
            _ = liveness.tick() => None,
        };
        let Some(res) = received else {
            if liveness.is_dead() || stream.ping().await.is_err() {
                return None;
            }
            continue;
        };
        match res {
            // Control frames arrive as an empty payload: they prove the peer is
            // alive but are not the relay request.
            Some(Ok(bytes)) if bytes.is_empty() => liveness.inbound(),
            other => return other,
        }
    }
}

/// Checks a configured relay key and pairs a request with a waiting connection.
async fn make_pair_(stream: impl StreamTrait, addr: SocketAddr, key: &str, limiter: Limiter) {
    let mut stream = stream;
    stream.set_max_packet_length(MAX_RELAY_REQUEST_LEN);
    if let Some(Ok(bytes)) = first_message(&mut stream).await {
        if let Ok(msg_in) = RendezvousMessage::parse_from_bytes(&bytes) {
            if let Some(rendezvous_message::Union::RequestRelay(rf)) = msg_in.union {
                // The pair id is attacker-chosen text: escape it before it
                // reaches a log line (SPEC_WALL §3).
                let log_uuid = display_id(&rf.uuid);
                if !key.is_empty() && rf.licence_key != key {
                    log::warn!("Relay authentication failed from {} - invalid key", addr);
                    return;
                }
                if !rf.uuid.is_empty() {
                    let mut peers = PEERS.lock().await;
                    if let Some((_, waiting_addr, mut peer, waiting_id)) = peers.remove(&rf.uuid) {
                        // The guard stays held until the session is registered,
                        // so the park-time pair-id check below and this insert
                        // see the same `PEERS` state: nothing parks for an id
                        // between its pair-up and its registration. No path
                        // takes `PEERS` while holding another registry lock.
                        // Gate and admission run before any registry work: a
                        // refused pair closes both legs by dropping them, and
                        // a live override of the cap gates new pair-ups only
                        // (SPEC_WALL §2.2).
                        let pair_ids = [rf.id.clone(), waiting_id.clone()];
                        match admit_pair(&pair_ids).await {
                            Admission::Admitted => {}
                            Admission::Denied(reason) => {
                                drop(peers);
                                let fingerprint = match reason {
                                    DenyReason::Drain => "drain".to_owned(),
                                    DenyReason::Quota => format!(
                                        "quota:{}:{}",
                                        display_id(&rf.id),
                                        MAX_SESSIONS_PER_ID.load(Ordering::SeqCst)
                                    ),
                                };
                                if warn_denial_once(&rf.uuid, &fingerprint).await {
                                    log::warn!(
                                        "Refused pair {} from {}: {:?} gate",
                                        log_uuid,
                                        addr,
                                        reason
                                    )
                                }
                                return;
                            }
                        }
                        DENIAL_WARNS.lock().await.remove(&rf.uuid);
                        log::info!("Relayrequest {} from {} got paired", log_uuid, addr);
                        let id = usage_id(&addr);
                        let (cancel, mut cancel_rx) = watch::channel(false);
                        USAGE.write().await.insert(id.clone(), Default::default());
                        SESSIONS.write().await.insert(
                            rf.uuid.clone(),
                            SessionInfo {
                                start: std::time::Instant::now(),
                                a: addr,
                                b: waiting_addr,
                                cancel: cancel.clone(),
                                id_a: rf.id.clone(),
                                id_b: waiting_id.clone(),
                            },
                        );
                        drop(peers);
                        if !stream.is_ws() && !peer.is_ws() {
                            peer.set_raw();
                            stream.set_raw();
                            log::info!("Both are raw");
                        } else {
                            // A leg that stays framed now carries session data; the
                            // session bound is what a websocket leg accepts anyway,
                            // so frame headers alone cannot drive allocation beyond it.
                            peer.set_max_packet_length(MAX_RELAY_SESSION_LEN);
                            stream.set_max_packet_length(MAX_RELAY_SESSION_LEN);
                        }
                        let end = relay(
                            addr,
                            &mut stream,
                            &mut peer,
                            limiter,
                            id.clone(),
                            &mut cancel_rx,
                        )
                        .await;
                        log::info!(
                            "Relay of {} closed: {} after {}s",
                            addr,
                            end.reason.as_str(),
                            end.elapsed_secs
                        );
                        // The session is over: it leaves the console `sessions`
                        // view together with its usage numbers, and the
                        // ownership-checked teardown releases its slots
                        // (finish_pair).
                        finish_pair(
                            &rf.uuid,
                            addr,
                            waiting_addr,
                            &pair_ids[0],
                            &pair_ids[1],
                            end,
                        )
                        .await;
                        USAGE.write().await.remove(&id);
                    } else {
                        // Drain gate at park time (SPEC_WALL §2.2): a leg that
                        // arrives while draining gets no waiting slot, counted
                        // and warn-rate-limited. A leg parked before drain
                        // started is not swept; a pairing attempt during drain
                        // refuses it at the pair-up gate. Checked before the
                        // pair-id gate, as at pair-up (Q9): a refusal during a
                        // drain always counts as `drain`.
                        if DRAINING.load(Ordering::SeqCst) {
                            drop(peers);
                            SESSIONS_DENIED_DRAIN.fetch_add(1, Ordering::SeqCst);
                            if warn_denial_once(&rf.uuid, "drain").await {
                                log::warn!(
                                    "Refused waiting leg {} from {}: drain gate",
                                    log_uuid,
                                    addr
                                );
                            }
                            return;
                        }
                        // Waiting-leg cap (SPEC_WALL §8.1): the registry of
                        // waiting legs is bounded, so a client that opens legs
                        // without completing a relay request cannot fill it.
                        // The count comes from the guard this path already
                        // holds, so no second lock is taken and the check and
                        // the insert stay in one critical section. Checked
                        // after the drain gate, so a refusal during a drain
                        // counts as `drain` (Q9).
                        if !waiting_legs::admits(peers.len()) {
                            drop(peers);
                            waiting_legs::count_denial();
                            if waiting_legs::warn_due() {
                                log::warn!(
                                    "Refused waiting leg {} from {}: waiting cap reached",
                                    log_uuid,
                                    addr
                                );
                            }
                            return;
                        }
                        // Pair-id gate at park time (SPEC_WALL §2.2): a live
                        // session owns its pair id until it ends. First-party
                        // clients draw one fresh UUID per session and announce
                        // it on both of its legs, so a further leg naming a
                        // live session's id belongs to no session. Letting it
                        // pair would replace the registry entry and hide the
                        // running session from `sessions`, `kill` and `history`.
                        if SESSIONS.read().await.contains_key(&rf.uuid) {
                            drop(peers);
                            SESSIONS_DENIED_IN_USE.fetch_add(1, Ordering::SeqCst);
                            if warn_denial_once(&rf.uuid, "in_use").await {
                                log::warn!(
                                    "Refused relay request {} from {}: pair id already in use",
                                    log_uuid,
                                    addr
                                );
                            }
                            return;
                        }
                        log::info!("New relay request {} from {}", log_uuid, addr);
                        let generation = Arc::new(());
                        peers.insert(
                            rf.uuid.clone(),
                            (generation.clone(), addr, Box::new(stream), rf.id.clone()),
                        );
                        drop(peers);
                        // A leg parked again: the cap is no longer reached, so
                        // the next flood warns again (SPEC_WALL §8.1).
                        waiting_legs::rearm_warn();
                        sleep(30.).await;
                        expire_waiter(&mut *PEERS.lock().await, &rf.uuid, &generation);
                    }
                }
            }
        }
    }
}

/// Closes the session (or waiting leg) with this pair id from the loopback
/// console. An active session is signalled so its relay loop breaks and runs
/// the usual ownership-checked teardown; a waiting leg is dropped, which closes
/// its socket and lets its 30s expiry find nothing left to remove.
async fn kill_session(uuid: &str) -> String {
    let active = SESSIONS
        .read()
        .await
        .get(uuid)
        .map(|session| session.cancel.send(true).is_ok());
    if active == Some(true) {
        return "true\n".to_owned();
    }
    if active.is_none() && PEERS.lock().await.remove(uuid).is_some() {
        return "true\n".to_owned();
    }
    "false\n".to_owned()
}

/// Removes a waiting connection only if it still owns the requested pair ID.
fn expire_waiter(peers: &mut HashMap<String, WaitingPeer>, id: &str, generation: &Arc<()>) {
    if peers.get(id).map(|(current, _, _, _)| Arc::ptr_eq(current, generation)).unwrap_or(false) {
        peers.remove(id);
    }
}

/// Forwards traffic in both directions while enforcing relay limits and
/// timeouts, and reports its final transfer total, duration and a classified
/// end reason (SPEC_WALL §2.2). `RELAYED_BITS_TOTAL` grows with per-tick deltas plus
/// the final remainder, never from cumulative `USAGE` rows.
async fn relay(
    addr: SocketAddr,
    stream: &mut impl StreamTrait,
    peer: &mut Box<dyn StreamTrait>,
    total_limiter: Limiter,
    id: String,
    cancel: &mut watch::Receiver<bool>,
) -> RelayEnd {
    let started = std::time::Instant::now();
    let ip = addr.ip().to_string();
    // The dual-stack listener reports an IPv4 client as ::ffff:a.b.c.d; lists may hold either form.
    let unmapped = hbb_common::try_into_v4(addr).ip().to_string();
    let listed = |list: &HashSet<String>| list.contains(&ip) || list.contains(&unmapped);
    let mut tm = std::time::Instant::now();
    let mut elapsed = 0;
    let mut total = 0;
    let mut total_s = 0;
    let mut highest_s = 0;
    let mut accounted = 0u64;
    let mut downgrade: bool = false;
    let mut blacked: bool = false;
    let sb = SINGLE_BANDWIDTH.load(Ordering::SeqCst) as f64;
    let limiter = <Limiter>::new(sb);
    let blacklist_limiter = <Limiter>::new(LIMIT_SPEED.load(Ordering::SeqCst) as _);
    let downgrade_threshold =
        (sb * DOWNGRADE_THRESHOLD_100.load(Ordering::SeqCst) as f64 / 100. / 1000.) as usize; // in bit/ms
    // The tick is the only loop pass a quiet session gets, and the accounting
    // below runs after a pass: at a longer period a burst followed by silence
    // stayed at 0.00MB in `sessions` and `usage` until the next tick.
    let mut timer = interval(Duration::from_secs(1));
    let mut last_recv_time = std::time::Instant::now();
    let reason;
    loop {
        tokio::select! {
            res = peer.recv() => {
                match res {
                    Some(Ok(bytes)) => {
                        last_recv_time = std::time::Instant::now();
                        let nb = bytes.len() * 8;
                        if blacked || downgrade {
                            blacklist_limiter.consume(nb).await;
                        } else {
                            limiter.consume(nb).await;
                        }
                        total_limiter.consume(nb).await;
                        total += nb;
                        total_s += nb;
                        if !bytes.is_empty() {
                            let sent = timeout(30_000, stream.send_raw(bytes.into())).await;
                            if !matches!(sent, Ok(Ok(()))) {
                                reason = EndReason::Error;
                                break;
                            }
                        }
                    }
                    // A leg receive error is a transport failure, not a clean
                    // close (SPEC_WALL §2.2: the loop must classify them).
                    Some(Err(_)) => {
                        reason = EndReason::Error;
                        break;
                    }
                    None => {
                        reason = EndReason::Closed;
                        break;
                    }
                }
            },
            res = stream.recv() => {
                match res {
                    Some(Ok(bytes)) => {
                        last_recv_time = std::time::Instant::now();
                        let nb = bytes.len() * 8;
                        if blacked || downgrade {
                            blacklist_limiter.consume(nb).await;
                        } else {
                            limiter.consume(nb).await;
                        }
                        total_limiter.consume(nb).await;
                        total += nb;
                        total_s += nb;
                        if !bytes.is_empty() {
                            let sent = timeout(30_000, peer.send_raw(bytes.into())).await;
                            if !matches!(sent, Ok(Ok(()))) {
                                reason = EndReason::Error;
                                break;
                            }
                        }
                    }
                    Some(Err(_)) => {
                        reason = EndReason::Error;
                        break;
                    }
                    None => {
                        reason = EndReason::Closed;
                        break;
                    }
                }
            },
            _ = timer.tick() => {
                if last_recv_time.elapsed().as_secs() > 30 {
                    reason = EndReason::Error;
                    break;
                }
            },
            _ = cancel.changed() => {
                if *cancel.borrow() {
                    reason = EndReason::Killed;
                    break;
                }
            }
        }

        let n = tm.elapsed().as_millis() as usize;
        if n >= 1_000 {
            if listed(&*BLOCKLIST.read().await) {
                log::info!("{} blocked", ip);
                reason = EndReason::Killed;
                break;
            }
            blacked = listed(&*BLACKLIST.read().await);
            tm = std::time::Instant::now();
            let speed = total_s / n;
            if speed > highest_s {
                highest_s = speed;
            }
            elapsed += n;
            USAGE.write().await.insert(
                id.clone(),
                (elapsed as _, total as _, highest_s as _, speed as _),
            );
            total_s = 0;
            let total_now = total as u64;
            if total_now > accounted {
                RELAYED_BITS_TOTAL.fetch_add(total_now - accounted, Ordering::SeqCst);
                accounted = total_now;
            }
            if elapsed > DOWNGRADE_START_CHECK.load(Ordering::SeqCst)
                && !downgrade
                && total > elapsed * downgrade_threshold
            {
                downgrade = true;
                log::info!(
                    "Downgrade {}, exceed downgrade threshold {}bit/ms in {}ms",
                    id,
                    downgrade_threshold,
                    elapsed
                );
            }
        }
    }
    let total_bits = total as u64;
    RELAYED_BITS_TOTAL.fetch_add(total_bits.saturating_sub(accounted), Ordering::SeqCst);
    RelayEnd {
        total_bits,
        elapsed_secs: started.elapsed().as_secs(),
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestStream {
        data: Option<BytesMut>,
        blocked: bool,
    }

    #[async_trait]
    impl StreamTrait for TestStream {
        /// Provides the test stream receive behavior.
        async fn recv(&mut self) -> Option<Result<BytesMut, Error>> {
            match self.data.take() {
                Some(data) => Some(Ok(data)),
                None => std::future::pending().await,
            }
        }
        /// Simulates a relay write for the test stream.
        async fn send_raw(&mut self, _: Bytes) -> ResultType<()> {
            if self.blocked { std::future::pending().await } else { Ok(()) }
        }
        /// Uses non-WebSocket framing for the test stream.
        fn is_ws(&self) -> bool { false }
        /// Leaves the test stream unchanged when raw mode is requested.
        fn set_raw(&mut self) {}
        fn set_max_packet_length(&mut self, _: usize) {}
    }

    /// Checks that a blocked relay write ends with a timeout in the selected direction.
    async fn check_blocked_send(from_peer: bool) {
        let mut stream = TestStream {
            data: if from_peer { None } else { Some(BytesMut::from(&b"x"[..])) },
            blocked: from_peer,
        };
        let mut peer: Box<dyn StreamTrait> = Box::new(TestStream {
            data: if from_peer { Some(BytesMut::from(&b"x"[..])) } else { None },
            blocked: !from_peer,
        });
        let (_cancel_tx, mut cancel_rx) = watch::channel(false);
        let end = timeout(35_000, relay(
            "127.0.0.1:1".parse().unwrap(), &mut stream, &mut peer,
            Limiter::new(1_000_000.), "blocked-send-test".to_owned(),
            &mut cancel_rx,
        )).await.expect("a blocked relay write must finish within its deadline");
        assert_eq!(
            end.reason,
            EndReason::Error,
            "a blocked write must be classified as an error"
        );
    }

    /// Checks that stalled writes time out in either relay direction.
    #[tokio::test]
    async fn blocked_writes_in_both_directions_time_out() {
        tokio::join!(check_blocked_send(false), check_blocked_send(true));
    }

    #[tokio::test]
    async fn only_a_blocklisted_ipv4_client_on_the_dual_stack_listener_is_cut_off() {
        // The plain form is what `ba` is usually given; the mapped one is what `usage` shows.
        // A client not listed must outlive the first list check, which runs at 3 s.
        for (entry, client, cut_off) in [
            ("192.0.2.55", "[::ffff:192.0.2.55]:1", true),
            ("::ffff:192.0.2.55", "[::ffff:192.0.2.55]:1", true),
            ("192.0.2.55", "[::ffff:192.0.2.56]:1", false),
        ] {
            BLOCKLIST.write().await.insert(entry.to_owned());
            let mut stream = TestStream {
                data: None,
                blocked: false,
            };
            let mut peer: Box<dyn StreamTrait> = Box::new(TestStream {
                data: None,
                blocked: false,
            });
            let (_cancel_tx, mut cancel_rx) = watch::channel(false);
            let result = timeout(
                if cut_off { 10_000 } else { 4_000 },
                relay(
                    client.parse().unwrap(),
                    &mut stream,
                    &mut peer,
                    Limiter::new(1_000_000.),
                    "blocklist-test".to_owned(),
                    &mut cancel_rx,
                ),
            )
            .await;
            BLOCKLIST.write().await.remove(entry);
            assert!(
                matches!((cut_off, &result), (true, Ok(end)) if end.reason == EndReason::Killed)
                    || matches!((cut_off, &result), (false, Err(_))),
                "client {client}, blocklist entry {entry}: blocklist cut must classify as killed"
            );
        }
    }

    #[tokio::test]
    async fn a_client_blocklisted_in_either_form_is_refused_at_accept() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        for (entry, refused) in [
            ("192.0.2.57", true),
            ("::ffff:192.0.2.57", true),
            ("192.0.2.58", false),
        ] {
            BLOCKLIST.write().await.insert(entry.to_owned());
            let mut client = TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let addr = "[::ffff:192.0.2.57]:1".parse().unwrap();
            handle_connection(stream, addr, &Limiter::new(1_000_000.), "", false).await;
            BLOCKLIST.write().await.remove(entry);
            let read = timeout(1_000, client.read(&mut [0; 1])).await;
            assert!(
                matches!((refused, &read), (true, Ok(Ok(0))) | (false, Err(_))),
                "blocklist entry {entry}: {read:?}"
            );
        }
    }

    #[tokio::test]
    async fn help_lists_the_sessions_command() {
        assert!(check_cmd("h", Limiter::new(1.)).await.contains("sessions(s)"));
    }

    #[tokio::test]
    async fn sessions_command_lists_active_and_waiting_legs() {
        let a: SocketAddr = "192.0.2.10:21116".parse().unwrap();
        let b: SocketAddr = "192.0.2.11:21117".parse().unwrap();
        let waiting_addr: SocketAddr = "192.0.2.12:21118".parse().unwrap();

        SESSIONS.write().await.insert(
            "active-uuid".to_owned(),
            SessionInfo {
                start: std::time::Instant::now(),
                a,
                b,
                cancel: watch::channel(false).0,
                id_a: "active-id-a".to_owned(),
                id_b: "active-id-b".to_owned(),
            },
        );
        USAGE.write()
            .await
            .insert(usage_id(&a), (1_500, 80_000_000, 12_000, 9_000));
        PEERS.lock().await.insert(
            "waiting-uuid".to_owned(),
            (
                Arc::new(()),
                waiting_addr,
                Box::new(TestStream {
                    data: None,
                    blocked: false,
                }) as Box<dyn StreamTrait>,
                "waiting-id".to_owned(),
            ),
        );
        SESSIONS.write().await.insert(
            "bare-uuid".to_owned(),
            SessionInfo {
                start: std::time::Instant::now(),
                a: "192.0.2.13:1".parse().unwrap(),
                b: "192.0.2.14:1".parse().unwrap(),
                cancel: watch::channel(false).0,
                id_a: String::new(),
                id_b: String::new(),
            },
        );

        let out = check_cmd("sessions", Limiter::new(1.)).await;
        assert!(
            out.contains(&format!("active-uuid: {a} <-> {b}, 0s 9.54MB 9000kb/s")),
            "active session line wrong: {out}"
        );
        assert!(
            out.contains("bare-uuid: 192.0.2.13:1 <-> 192.0.2.14:1, 0s\n"),
            "session without usage numbers must print without traffic: {out}"
        );
        assert!(
            out.contains(&format!("waiting-uuid: waiting from {waiting_addr}\n")),
            "waiting leg line wrong: {out}"
        );
        let active_at = out.find("active-uuid").expect("active session missing");
        let bare_at = out.find("bare-uuid").expect("bare session missing");
        let waiting_at = out.find("waiting-uuid").expect("waiting leg missing");
        assert!(active_at < bare_at && bare_at < waiting_at, "ordering wrong: {out}");

        SESSIONS.write().await.remove("active-uuid");
        USAGE.write().await.remove(&usage_id(&a));
        SESSIONS.write().await.remove("bare-uuid");
        PEERS.lock().await.remove("waiting-uuid");
        let after = check_cmd("sessions", Limiter::new(1.)).await;
        assert!(
            !after.contains("active-uuid")
                && !after.contains("bare-uuid")
                && !after.contains("waiting-uuid"),
            "own entries not cleaned up: {after}"
        );
    }

    #[tokio::test]
    async fn sessions_command_joins_ipv6_usage_numbers() {
        let a: SocketAddr = "[2001:db8::10]:21116".parse().unwrap();
        let b: SocketAddr = "[2001:db8::11]:21117".parse().unwrap();

        SESSIONS.write().await.insert(
            "ipv6-uuid".to_owned(),
            SessionInfo {
                start: std::time::Instant::now(),
                a,
                b,
                cancel: watch::channel(false).0,
                id_a: "ipv6-id-a".to_owned(),
                id_b: "ipv6-id-b".to_owned(),
            },
        );
        USAGE.write()
            .await
            .insert(usage_id(&a), (1_500, 80_000_000, 12_000, 9_000));

        let out = check_cmd("sessions", Limiter::new(1.)).await;
        assert!(
            out.contains(&format!("ipv6-uuid: {a} <-> {b}, 0s 9.54MB 9000kb/s")),
            "an IPv6 session must join its usage numbers: {out}"
        );

        SESSIONS.write().await.remove("ipv6-uuid");
        USAGE.write().await.remove(&usage_id(&a));
        let after = check_cmd("sessions", Limiter::new(1.)).await;
        assert!(
            !after.contains("ipv6-uuid"),
            "own entry not cleaned up: {after}"
        );
    }

    #[tokio::test]
    async fn help_lists_the_kill_command() {
        assert!(check_cmd("h", Limiter::new(1.))
            .await
            .contains("kill(k) <uuid>"));
    }

    #[tokio::test]
    async fn kill_command_closes_active_session_and_waiting_leg() {
        let a: SocketAddr = "192.0.2.21:21116".parse().unwrap();
        let b: SocketAddr = "192.0.2.22:21117".parse().unwrap();
        let (cancel, cancel_rx) = watch::channel(false);
        SESSIONS.write().await.insert(
            "kill-active".to_owned(),
            SessionInfo {
                start: std::time::Instant::now(),
                a,
                b,
                cancel,
                id_a: "kill-id-a".to_owned(),
                id_b: "kill-id-b".to_owned(),
            },
        );

        assert_eq!(
            check_cmd("kill kill-active", Limiter::new(1.)).await,
            "true\n"
        );
        assert!(
            cancel_rx.has_changed().unwrap_or(false),
            "the relay loop was not signalled"
        );
        // The relay loop removes its entry after the signal; the test clears the
        // one it injected itself.
        SESSIONS.write().await.remove("kill-active");

        PEERS.lock().await.insert(
            "kill-waiting".to_owned(),
            (
                Arc::new(()),
                "192.0.2.23:21118".parse().unwrap(),
                Box::new(TestStream {
                    data: None,
                    blocked: false,
                }) as Box<dyn StreamTrait>,
                "kill-waiting-id".to_owned(),
            ),
        );
        assert_eq!(check_cmd("k kill-waiting", Limiter::new(1.)).await, "true\n");
        assert!(
            PEERS.lock().await.get("kill-waiting").is_none(),
            "waiting leg survived the kill"
        );

        assert_eq!(
            check_cmd("kill kill-unknown", Limiter::new(1.)).await,
            "false\n"
        );
    }

    // Serializes tests that mutate process-wide guardrail state, so parallel
    // unit tests stay deterministic.
    lazy_static::lazy_static! {
        static ref GUARDRAIL_TEST_LOCK: tokio::sync::Mutex<()> = Default::default();
    }

    fn history_entry(uuid: &str, id_a: &str, id_b: &str) -> HistoryEntry {
        HistoryEntry {
            uuid: uuid.to_owned(),
            a: "192.0.2.30:1000".parse().unwrap(),
            b: "192.0.2.31:1001".parse().unwrap(),
            id_a: id_a.to_owned(),
            id_b: id_b.to_owned(),
            elapsed_secs: 7,
            total_bits: 8 * 1024 * 1024,
            reason: EndReason::Closed,
        }
    }

    #[tokio::test]
    async fn help_lists_the_guardrail_commands() {
        let out = check_cmd("h", Limiter::new(1.)).await;
        for line in ["quota(q)", "drain(d)", "history(hy)"] {
            assert!(out.contains(line), "help misses {line}: {out}");
        }
    }

    #[tokio::test]
    async fn quota_command_answers_query_setter_and_invalid_arguments() {
        let _guard = GUARDRAIL_TEST_LOCK.lock().await;
        MAX_SESSIONS_PER_ID.store(0, Ordering::SeqCst);
        assert_eq!(check_cmd("quota", Limiter::new(1.)).await, "cap: 0\n");
        assert_eq!(check_cmd("q 2", Limiter::new(1.)).await, "cap: 2\n");
        assert_eq!(check_cmd("quota abc", Limiter::new(1.)).await, "cap: 2\n");
        assert_eq!(check_cmd("quota 70000", Limiter::new(1.)).await, "cap: 2\n");
        ACTIVE_PER_ID.write().await.insert("rank-me".to_owned(), 2);
        let out = check_cmd("quota", Limiter::new(1.)).await;
        assert!(out.contains("rank-me: 2\n"), "ranking missing: {out}");
        ACTIVE_PER_ID.write().await.remove("rank-me");
        assert_eq!(check_cmd("quota 0", Limiter::new(1.)).await, "cap: 0\n");
    }

    #[tokio::test]
    async fn quota_gate_admits_a_pair_without_an_announced_id() {
        let _guard = GUARDRAIL_TEST_LOCK.lock().await;
        MAX_SESSIONS_PER_ID.store(0, Ordering::SeqCst);
        // The first-party controlled leg announces no id at all (upstream sends
        // `RequestRelay { licence_key, uuid, ..Default::default() }`): an absent
        // identity is no quota key and must not refuse the pair.
        assert_eq!(
            admit_pair(&[String::new(), "one-quota-id".to_owned()]).await,
            Admission::Admitted
        );
        {
            let active = ACTIVE_PER_ID.read().await;
            assert!(!active.contains_key(""), "an empty ID became a quota key");
            assert_eq!(active.get("one-quota-id"), Some(&1));
        }
        release_pair_ids(&[String::new(), "one-quota-id".to_owned()]).await;
        assert!(!ACTIVE_PER_ID.read().await.contains_key("one-quota-id"));
    }

    #[tokio::test]
    async fn quota_gate_refuses_an_over_bound_id() {
        let _guard = GUARDRAIL_TEST_LOCK.lock().await;
        MAX_SESSIONS_PER_ID.store(0, Ordering::SeqCst);
        let before = SESSIONS_DENIED_QUOTA.load(Ordering::SeqCst);
        let over = "x".repeat(QUOTA_KEY_MAX_BYTES + 1);
        assert_eq!(
            admit_pair(std::slice::from_ref(&over)).await,
            Admission::Denied(DenyReason::Quota)
        );
        assert!(SESSIONS_DENIED_QUOTA.load(Ordering::SeqCst) > before);
        let active = ACTIVE_PER_ID.read().await;
        assert!(!active.contains_key(&over), "an over-bound ID became a quota key");
    }

    #[tokio::test]
    async fn quota_gate_counts_a_shared_announced_id_once() {
        let _guard = GUARDRAIL_TEST_LOCK.lock().await;
        MAX_SESSIONS_PER_ID.store(1, Ordering::SeqCst);
        let id = "shared-quota-id";
        assert_eq!(
            admit_pair(&[id.to_owned(), id.to_owned()]).await,
            Admission::Admitted
        );
        assert_eq!(ACTIVE_PER_ID.read().await.get(id), Some(&1));
        assert_eq!(
            admit_pair(&[id.to_owned(), "other-quota-id".to_owned()]).await,
            Admission::Denied(DenyReason::Quota)
        );
        release_pair_ids(&[id.to_owned(), id.to_owned()]).await;
        assert!(!ACTIVE_PER_ID.read().await.contains_key(id));
        MAX_SESSIONS_PER_ID.store(0, Ordering::SeqCst);
    }

    #[tokio::test]
    async fn concurrent_pair_ups_cannot_exceed_the_cap() {
        let _guard = GUARDRAIL_TEST_LOCK.lock().await;
        MAX_SESSIONS_PER_ID.store(1, Ordering::SeqCst);
        let id = "concurrent-quota-id".to_owned();
        let one = admit_pair(std::slice::from_ref(&id));
        let two = admit_pair(std::slice::from_ref(&id));
        let (a, b) = tokio::join!(one, two);
        let admitted = [a, b]
            .iter()
            .filter(|result| matches!(result, Admission::Admitted))
            .count();
        assert_eq!(admitted, 1, "concurrent same-ID pair-ups must admit exactly one");
        assert_eq!(ACTIVE_PER_ID.read().await.get(&id).copied(), Some(1));
        release_pair_ids(std::slice::from_ref(&id)).await;
        assert!(!ACTIVE_PER_ID.read().await.contains_key(&id));
        MAX_SESSIONS_PER_ID.store(0, Ordering::SeqCst);
    }

    #[tokio::test]
    async fn reused_pair_id_still_releases_its_quota_slots() {
        let _guard = GUARDRAIL_TEST_LOCK.lock().await;
        MAX_SESSIONS_PER_ID.store(0, Ordering::SeqCst);
        HISTORY_CAPACITY.store(4, Ordering::SeqCst);
        let uuid = "reuse-quota-uuid";
        let id_a = "reuse-quota-id-a";
        let id_b = "reuse-quota-id-b";
        let (a1, b1): (SocketAddr, SocketAddr) = (
            "192.0.2.61:1000".parse().unwrap(),
            "192.0.2.62:1001".parse().unwrap(),
        );
        let (a2, b2): (SocketAddr, SocketAddr) = (
            "192.0.2.63:1002".parse().unwrap(),
            "192.0.2.64:1003".parse().unwrap(),
        );

        for (a, b) in [(a1, b1), (a2, b2)] {
            assert_eq!(
                admit_pair(&[id_a.to_owned(), id_b.to_owned()]).await,
                Admission::Admitted
            );
            SESSIONS.write().await.insert(
                uuid.to_owned(),
                SessionInfo {
                    start: std::time::Instant::now(),
                    a,
                    b,
                    cancel: watch::channel(false).0,
                    id_a: id_a.to_owned(),
                    id_b: id_b.to_owned(),
                },
            );
        }
        assert_eq!(ACTIVE_PER_ID.read().await.get(id_a).copied(), Some(2));

        // The first pair ends after its registry entry was replaced by the
        // second (same client-chosen pair id). It must still release its slots
        // without touching the replacement's entry (Q13).
        finish_pair(
            uuid,
            a1,
            b1,
            id_a,
            id_b,
            RelayEnd {
                total_bits: 0,
                elapsed_secs: 0,
                reason: EndReason::Closed,
            },
        )
        .await;
        assert_eq!(
            ACTIVE_PER_ID.read().await.get(id_a).copied(),
            Some(1),
            "an ended pair leaked its quota slot after pair-id reuse"
        );
        assert!(
            SESSIONS.read().await.contains_key(uuid),
            "the ended pair removed its replacement's entry"
        );
        assert!(
            HISTORY.read().await.iter().all(|entry| entry.a != a1),
            "the history recorded a pair whose registry entry was not its own (Q14)"
        );

        finish_pair(
            uuid,
            a2,
            b2,
            id_a,
            id_b,
            RelayEnd {
                total_bits: 0,
                elapsed_secs: 0,
                reason: EndReason::Closed,
            },
        )
        .await;
        assert!(!ACTIVE_PER_ID.read().await.contains_key(id_a));
        assert!(!ACTIVE_PER_ID.read().await.contains_key(id_b));
        assert!(!SESSIONS.read().await.contains_key(uuid));
        {
            let history = HISTORY.read().await;
            assert_eq!(
                history.len(),
                1,
                "the owning pair's end must be recorded once"
            );
            assert_eq!(history[0].a, a2);
        }
        HISTORY.write().await.clear();
        HISTORY_CAPACITY.store(DEFAULT_HISTORY_CAPACITY, Ordering::SeqCst);
    }

    #[tokio::test]
    async fn console_views_escape_control_characters_in_pair_ids() {
        let _guard = GUARDRAIL_TEST_LOCK.lock().await;
        HISTORY_CAPACITY.store(DEFAULT_HISTORY_CAPACITY, Ordering::SeqCst);
        HISTORY.write().await.clear();
        let uuid = "bad\nforged-line";
        SESSIONS.write().await.insert(
            uuid.to_owned(),
            SessionInfo {
                start: std::time::Instant::now(),
                a: "192.0.2.70:1000".parse().unwrap(),
                b: "192.0.2.71:1001".parse().unwrap(),
                cancel: watch::channel(false).0,
                id_a: "id-a".to_owned(),
                id_b: "id-b".to_owned(),
            },
        );
        let out = check_cmd("sessions", Limiter::new(1.)).await;
        assert!(
            out.contains("bad\\x0aforged-line: "),
            "a pair id must be escaped in the sessions view: {out}"
        );
        assert!(
            !out.lines().any(|line| line.starts_with("forged-line")),
            "a pair id forged an extra console line: {out}"
        );
        SESSIONS.write().await.remove(uuid);

        record_history(history_entry(uuid, "id-a", "id-b")).await;
        let out = check_cmd("history", Limiter::new(1.)).await;
        assert!(
            out.contains("bad\\x0aforged-line: "),
            "a pair id must be escaped in the history view: {out}"
        );
        assert_eq!(
            out.lines().count(),
            1,
            "a pair id must not forge extra reply lines: {out}"
        );
        HISTORY.write().await.clear();
    }

    #[tokio::test]
    async fn drain_command_answers_every_argument_with_its_state() {
        let _guard = GUARDRAIL_TEST_LOCK.lock().await;
        DRAINING.store(false, Ordering::SeqCst);
        assert_eq!(check_cmd("drain", Limiter::new(1.)).await, "DRAINING: off\n");
        assert_eq!(check_cmd("d on", Limiter::new(1.)).await, "DRAINING: on\n");
        assert_eq!(check_cmd("drain", Limiter::new(1.)).await, "DRAINING: on\n");
        assert_eq!(
            check_cmd("drain banana", Limiter::new(1.)).await,
            "DRAINING: on\n"
        );
        assert_eq!(check_cmd("drain off", Limiter::new(1.)).await, "DRAINING: off\n");
        assert_eq!(
            check_cmd("d restart", Limiter::new(1.)).await,
            "DRAINING: off\n"
        );
        DRAINING.store(false, Ordering::SeqCst);
    }

    #[tokio::test]
    async fn drain_gate_refuses_before_the_quota_gate() {
        let _guard = GUARDRAIL_TEST_LOCK.lock().await;
        DRAINING.store(true, Ordering::SeqCst);
        MAX_SESSIONS_PER_ID.store(1, Ordering::SeqCst);
        let drain_before = SESSIONS_DENIED_DRAIN.load(Ordering::SeqCst);
        let quota_before = SESSIONS_DENIED_QUOTA.load(Ordering::SeqCst);
        assert_eq!(
            admit_pair(&["drain-quota-id".to_owned()]).await,
            Admission::Denied(DenyReason::Drain)
        );
        assert_eq!(SESSIONS_DENIED_DRAIN.load(Ordering::SeqCst), drain_before + 1);
        assert_eq!(SESSIONS_DENIED_QUOTA.load(Ordering::SeqCst), quota_before);
        DRAINING.store(false, Ordering::SeqCst);
        MAX_SESSIONS_PER_ID.store(0, Ordering::SeqCst);
    }

    #[tokio::test]
    async fn history_command_keeps_the_newest_entries_and_clears() {
        let _guard = GUARDRAIL_TEST_LOCK.lock().await;
        HISTORY_CAPACITY.store(2, Ordering::SeqCst);
        HISTORY.write().await.clear();
        record_history(history_entry("hist-1", "id-a1", "id-b1")).await;
        record_history(history_entry("hist-2", "id-a2", "id-b2")).await;
        record_history(history_entry("hist-3", "id-a3", "id-b3")).await;
        assert_eq!(HISTORY.read().await.len(), 2, "the ring must respect its capacity");
        let out = check_cmd("history", Limiter::new(1.)).await;
        assert!(out.contains("hist-2:") && out.contains("hist-3:"), "{out}");
        assert!(!out.contains("hist-1:"), "the oldest entry must be evicted: {out}");
        let newest = out.lines().next().unwrap_or_default();
        assert!(newest.starts_with("hist-3:"), "newest entry must come first: {out}");
        assert!(
            newest.contains("closed") && newest.contains("id-a3 <-> id-b3"),
            "the line must carry the end reason and both announced IDs: {out}"
        );
        assert_eq!(
            check_cmd("history 1", Limiter::new(1.)).await.lines().count(),
            1
        );
        assert_eq!(
            check_cmd("history clear", Limiter::new(1.)).await,
            "cleared\n"
        );
        assert!(check_cmd("history", Limiter::new(1.)).await.is_empty());
        HISTORY_CAPACITY.store(0, Ordering::SeqCst);
        record_history(history_entry("hist-off", "id-a", "id-b")).await;
        assert!(HISTORY.read().await.is_empty(), "capacity 0 must disable recording");
        assert_eq!(check_cmd("hy", Limiter::new(1.)).await, "");
        HISTORY_CAPACITY.store(DEFAULT_HISTORY_CAPACITY, Ordering::SeqCst);
    }

    #[tokio::test]
    async fn history_view_escapes_control_characters_in_announced_ids() {
        let _guard = GUARDRAIL_TEST_LOCK.lock().await;
        HISTORY_CAPACITY.store(DEFAULT_HISTORY_CAPACITY, Ordering::SeqCst);
        HISTORY.write().await.clear();
        record_history(history_entry("escape-uuid", "bad\nid", "id-b")).await;
        let out = check_cmd("history", Limiter::new(1.)).await;
        assert!(out.contains("bad\\x0aid"), "a newline must be escaped: {out}");
        assert_eq!(
            out.lines().count(),
            1,
            "an announced ID must not forge extra reply lines: {out}"
        );
        HISTORY.write().await.clear();
    }

    #[tokio::test]
    async fn history_clear_is_safe_while_sessions_finish() {
        let _guard = GUARDRAIL_TEST_LOCK.lock().await;
        HISTORY_CAPACITY.store(DEFAULT_HISTORY_CAPACITY, Ordering::SeqCst);
        HISTORY.write().await.clear();
        let writer = tokio::spawn(async {
            for i in 0..200 {
                record_history(history_entry(&format!("race-{i}"), "id-a", "id-b")).await;
            }
        });
        let clearer = tokio::spawn(async {
            for _ in 0..200 {
                HISTORY.write().await.clear();
            }
        });
        let (writer, clearer) = tokio::join!(writer, clearer);
        writer.unwrap();
        clearer.unwrap();
        assert!(
            HISTORY.read().await.len() <= DEFAULT_HISTORY_CAPACITY,
            "a concurrent clear must keep the ring consistent"
        );
        HISTORY.write().await.clear();
    }

    #[tokio::test]
    async fn metrics_exposition_is_complete_and_label_disciplined() {
        let out = build_metrics().await;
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
            assert!(out.contains(&format!("# HELP {name}")), "missing HELP for {name}");
            assert!(out.contains(&format!("# TYPE {name}")), "missing TYPE for {name}");
        }
        assert!(out.contains("rustdesk_relay_sessions_denied_total{reason=\"quota\"}"));
        assert!(out.contains("rustdesk_relay_sessions_denied_total{reason=\"drain\"}"));
        assert!(out.contains(&format!(
            "rustdesk_build_info{{version=\"{}\"}} 1",
            crate::version::VERSION
        )));
        assert!(out.ends_with('\n'), "the exposition must end with a final LF");
        for line in out.lines().filter(|line| line.starts_with("rustdesk_")) {
            assert_eq!(
                line.split_whitespace().count(),
                2,
                "sample line must not carry a timestamp: {line}"
            );
            if let Some(labels) = line.split('{').nth(1) {
                let labels = labels.split('}').next().unwrap_or_default();
                for label in labels.split(',') {
                    let key = label.split('=').next().unwrap_or_default();
                    assert!(
                        key == "version" || key == "reason",
                        "unexpected identity-bearing label {key} in {line}"
                    );
                }
            }
        }
    }

    #[test]
    fn invalid_env_values_fall_back_with_the_documented_default() {
        let name = "WAVE5_TEST_ENV_CAPACITY";
        std::env::remove_var(name);
        assert_eq!(env_capacity(name, 512), 512);
        std::env::set_var(name, "42");
        assert_eq!(env_capacity(name, 512), 42);
        std::env::set_var(name, "0");
        assert_eq!(env_capacity(name, 512), 0);
        std::env::set_var(name, "70000");
        assert_eq!(env_capacity(name, 512), 512);
        std::env::set_var(name, "abc");
        assert_eq!(env_capacity(name, 512), 512);
        std::env::remove_var(name);
    }
}

/// Returns the configured relay key or resolves a signing key to its public value.
fn get_server_sk(key: &str) -> ResultType<String> {
    let mut key = key.to_owned();
    if let Ok(sk) = base64::decode(&key) {
        if sk.len() == sign::SECRETKEYBYTES {
            log::info!("The key is a crypto private key");
            key = base64::encode(&sk[(sign::SECRETKEYBYTES / 2)..]);
        }
    }

    if key == "-" || key == "_" {
        let (pk, _) = crate::common::gen_sk(300)?;
        key = pk;
    }

    if !key.is_empty() {
        log::info!("Key: {}", key);
    }

    Ok(key)
}

#[async_trait]
trait StreamTrait: Send + Sync + 'static {
    async fn recv(&mut self) -> Option<Result<BytesMut, Error>>;
    async fn send_raw(&mut self, bytes: Bytes) -> ResultType<()>;
    /// Sends a transport-level keepalive probe; a transport without one does nothing.
    async fn ping(&mut self) -> ResultType<()> {
        Ok(())
    }
    fn is_ws(&self) -> bool;
    fn set_raw(&mut self);
    fn set_max_packet_length(&mut self, n: usize);
}

#[async_trait]
impl StreamTrait for FramedStream {
    async fn recv(&mut self) -> Option<Result<BytesMut, Error>> {
        self.next().await
    }

    async fn send_raw(&mut self, bytes: Bytes) -> ResultType<()> {
        self.send_bytes(bytes).await
    }

    fn is_ws(&self) -> bool {
        false
    }

    fn set_raw(&mut self) {
        self.set_raw();
    }

    fn set_max_packet_length(&mut self, n: usize) {
        self.codec_mut().set_max_packet_length(n);
    }
}

#[async_trait]
impl StreamTrait for tokio_tungstenite::WebSocketStream<TcpStream> {
    async fn recv(&mut self) -> Option<Result<BytesMut, Error>> {
        if let Some(msg) = self.next().await {
            match msg {
                Ok(msg) => {
                    match msg {
                        tungstenite::Message::Binary(bytes) => {
                            Some(Ok(bytes[..].into())) // to-do: poor performance
                        }
                        _ => Some(Ok(BytesMut::new())),
                    }
                }
                Err(err) => Some(Err(Error::new(std::io::ErrorKind::Other, err.to_string()))),
            }
        } else {
            None
        }
    }

    async fn send_raw(&mut self, bytes: Bytes) -> ResultType<()> {
        Ok(self.send(tungstenite::Message::Binary(bytes)).await?)
    }

    async fn ping(&mut self) -> ResultType<()> {
        Ok(self.send(tungstenite::Message::Ping(Bytes::new())).await?)
    }

    fn is_ws(&self) -> bool {
        true
    }

    fn set_raw(&mut self) {}

    fn set_max_packet_length(&mut self, n: usize) {
        self.set_config(|c| {
            c.max_message_size = Some(n.min(WS_DEFAULT_MAX_MESSAGE_SIZE));
            c.max_frame_size = Some(n.min(WS_DEFAULT_MAX_FRAME_SIZE));
        });
    }
}

#[cfg(test)]
mod message_size_tests {
    use super::*;
    use hbb_common::{bytes_codec::BytesCodec, tokio_util::codec::Encoder};

    async fn serve_one(ws: bool) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, addr) = listener.accept().await.unwrap();
            allow_err!(make_pair(stream, addr, "", <Limiter>::new(f64::INFINITY), ws).await);
        });
        addr
    }

    fn relay_request(uuid: &str) -> Vec<u8> {
        let mut msg = RendezvousMessage::new();
        msg.set_request_relay(RequestRelay {
            id: format!("{uuid}-id"),
            uuid: uuid.to_owned(),
            ..Default::default()
        });
        msg.write_to_bytes().unwrap()
    }

    #[hbb_common::tokio::test]
    async fn relay_request_over_the_bound_is_refused_on_its_header() {
        let addr = serve_one(false).await;
        let mut client = TcpStream::connect(addr).await.unwrap();
        let payload_len = MAX_RELAY_REQUEST_LEN + 1;
        let mut frame = BytesMut::new();
        BytesCodec::new()
            .encode(Bytes::from(vec![0u8; payload_len]), &mut frame)
            .unwrap();
        client.write_all(&frame[..frame.len() - payload_len]).await.unwrap();
        let mut byte = [0u8; 1];
        let read = timeout(5_000, client.read(&mut byte))
            .await
            .expect("hbbr waited for the payload of an oversized relay request");
        assert_eq!(read.unwrap(), 0);
    }

    async fn ws_client(addr: SocketAddr) -> tokio_tungstenite::WebSocketStream<TcpStream> {
        let stream = TcpStream::connect(addr).await.unwrap();
        tokio_tungstenite::client_async(format!("ws://{addr}"), stream)
            .await
            .unwrap()
            .0
    }

    #[hbb_common::tokio::test]
    async fn ws_relay_request_over_the_bound_is_refused_on_its_header() {
        let addr = serve_one(true).await;
        let mut ws = ws_client(addr).await;
        let client = ws.get_mut();
        let mut header = vec![0x82, 0xff];
        header.extend_from_slice(&(MAX_RELAY_REQUEST_LEN as u64 + 1).to_be_bytes());
        header.extend_from_slice(&[1, 2, 3, 4]);
        client.write_all(&header).await.unwrap();
        let mut buf = [0u8; 256];
        let closed = timeout(5_000, async {
            while client.read(&mut buf).await.unwrap_or(0) > 0 {}
        })
        .await;
        assert!(closed.is_ok(), "hbbr waited for the payload of an oversized relay request");
    }

    #[hbb_common::tokio::test]
    async fn paired_legs_carry_frames_past_the_relay_request_bound() {
        let uuid = "paired-legs";
        let ws_addr = serve_one(true).await;
        let tcp_addr = serve_one(false).await;
        let mut ws = ws_client(ws_addr).await;
        ws.send(tungstenite::Message::Binary(relay_request(uuid).into()))
            .await
            .unwrap();
        // Park the websocket leg first, so the tcp leg is the one that pairs.
        timeout(5_000, async {
            while !PEERS.lock().await.contains_key(uuid) {
                sleep(0.01).await;
            }
        })
        .await
        .expect("websocket leg never parked");
        let mut tcp = FramedStream::from(TcpStream::connect(tcp_addr).await.unwrap(), tcp_addr);
        tcp.send_bytes(relay_request(uuid).into()).await.unwrap();
        let big = vec![7u8; MAX_RELAY_REQUEST_LEN * 2];
        tcp.send_bytes(big.clone().into()).await.unwrap();
        let got = timeout(5_000, ws.next())
            .await
            .expect("relay did not forward the tcp frame")
            .expect("relay closed the websocket leg")
            .unwrap();
        assert_eq!(got.into_data(), big);
        ws.send(tungstenite::Message::Binary(big.clone().into()))
            .await
            .unwrap();
        let got = tcp
            .next_timeout(5_000)
            .await
            .expect("relay did not forward the websocket message")
            .unwrap();
        assert_eq!(&got[..], &big[..]);
    }
}

#[cfg(test)]
mod waiter_tests {
    use super::*;

    struct TestStream;

    #[async_trait]
    impl StreamTrait for TestStream {
        /// Provides the test stream receive behavior.
        async fn recv(&mut self) -> Option<Result<BytesMut, Error>> { None }
        /// Simulates a relay write for the test stream.
        async fn send_raw(&mut self, _: Bytes) -> ResultType<()> { Ok(()) }
        /// Uses non-WebSocket framing for the test stream.
        fn is_ws(&self) -> bool { false }
        /// Leaves the test stream unchanged when raw mode is requested.
        fn set_raw(&mut self) {}
        fn set_max_packet_length(&mut self, _: usize) {}
    }

    /// Checks that an old timeout cannot remove a replacement waiter.
    #[test]
    fn old_waiter_cannot_expire_a_reused_pair_id() {
        let old = Arc::new(());
        let current = Arc::new(());
        let mut peers: HashMap<String, WaitingPeer> = HashMap::new();
        peers.insert(
            "pair".to_owned(),
            (
                current.clone(),
                "192.0.2.1:21117".parse().unwrap(),
                Box::new(TestStream),
                "waiter-id".to_owned(),
            ),
        );
        expire_waiter(&mut peers, "pair", &old);
        assert!(peers.contains_key("pair"));
        expire_waiter(&mut peers, "pair", &current);
        assert!(!peers.contains_key("pair"));
    }

    /// Checks that the websocket port never wraps into the privileged range.
    #[test]
    fn websocket_port_rejects_ports_that_cannot_hold_port_plus_two() {
        assert_eq!(websocket_port(21117).unwrap(), 21119);
        assert_eq!(websocket_port(u16::MAX - 2).unwrap(), u16::MAX);
        assert!(websocket_port(u16::MAX - 1).is_err());
        assert!(websocket_port(u16::MAX).is_err());
    }
}

#[cfg(test)]
mod ws_liveness_tests {
    use super::*;

    fn relay_request(uuid: &str) -> Vec<u8> {
        let mut msg = RendezvousMessage::new();
        msg.set_request_relay(RequestRelay {
            id: format!("{uuid}-id"),
            uuid: uuid.to_owned(),
            ..Default::default()
        });
        msg.write_to_bytes().unwrap()
    }

    /// A control frame ahead of the relay request proves the leg is alive; it
    /// must not be taken for the request itself.
    #[hbb_common::tokio::test]
    async fn control_frame_before_the_relay_request_keeps_the_leg_waiting() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, addr) = listener.accept().await.unwrap();
            allow_err!(make_pair(stream, addr, "", <Limiter>::new(f64::INFINITY), true).await);
        });
        let stream = TcpStream::connect(addr).await.unwrap();
        let (mut ws, _) = tokio_tungstenite::client_async(format!("ws://{addr}"), stream)
            .await
            .unwrap();

        ws.send(tungstenite::Message::Ping(Bytes::new()))
            .await
            .unwrap();
        let pong = timeout(5_000, async {
            while let Some(Ok(msg)) = ws.next().await {
                if matches!(msg, tungstenite::Message::Pong(_)) {
                    return true;
                }
            }
            false
        })
        .await
        .expect("hbbr never answered the ping");
        assert!(pong, "hbbr closed the leg instead of answering the ping");

        ws.send(tungstenite::Message::Binary(relay_request("ping-first").into()))
            .await
            .unwrap();
        timeout(5_000, async {
            while !PEERS.lock().await.contains_key("ping-first") {
                sleep(0.01).await;
            }
        })
        .await
        .expect("the relay request after a control frame was never accepted");
    }
}
