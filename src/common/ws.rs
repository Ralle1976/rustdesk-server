//! Post-handshake WebSocket liveness.
//!
//! A websocket leg used to be closed by a fixed read deadline, so an idle but
//! alive client was dropped every 30s and reconnected in a loop
//! (rustdesk-server#704). A quiet leg is pinged instead, and only a leg that
//! stays silent past the deadline is dropped. The pre-handshake deadline stays
//! strict: a connection that never completes the upgrade is still closed.

use super::get_arg_opt;
use hbb_common::{log, sleep};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

const DEFAULT_HANDSHAKE_TIMEOUT_MS: u64 = 30_000;
const DEFAULT_PING_INTERVAL_MS: u64 = 15_000;
const DEFAULT_SILENCE_TIMEOUT_MS: u64 = 30_000;

/// Bounds for the three timing knobs (SPEC_WALL §8.2). A value outside the
/// range is not a value: it falls back to the documented default with one
/// warn line, like every other invalid knob in this fork.
const MIN_KNOB_MS: u64 = 100;
/// The silence deadline is raised to twice the ping interval, so the ping
/// interval must stay far below the silence ceiling — otherwise a huge
/// interval silently switches the half-open cleanup off.
const MAX_PING_INTERVAL_MS: u64 = 60_000;
/// The longest half-open leg the relay keeps, and the longest pre-upgrade
/// wait the slowloris guard allows.
const MAX_TIMEOUT_MS: u64 = 300_000;

static HANDSHAKE_TIMEOUT_MS: AtomicU64 = AtomicU64::new(DEFAULT_HANDSHAKE_TIMEOUT_MS);
static PING_INTERVAL_MS: AtomicU64 = AtomicU64::new(DEFAULT_PING_INTERVAL_MS);
static SILENCE_TIMEOUT_MS: AtomicU64 = AtomicU64::new(DEFAULT_SILENCE_TIMEOUT_MS);

/// Reads the websocket timing knobs once at start-up; an unparseable or
/// out-of-range value keeps the documented default with one warn line.
pub fn load_from_env() {
    let ping = env_ms(
        "WS_PING_INTERVAL_MS",
        DEFAULT_PING_INTERVAL_MS,
        (MIN_KNOB_MS, MAX_PING_INTERVAL_MS),
    );
    let silence = env_ms(
        "WS_SILENCE_TIMEOUT_MS",
        DEFAULT_SILENCE_TIMEOUT_MS,
        (MIN_KNOB_MS, MAX_TIMEOUT_MS),
    );
    let clamped = clamp_silence(ping, silence);
    if clamped != silence {
        log::warn!("WS_SILENCE_TIMEOUT_MS={silence} is below twice WS_PING_INTERVAL_MS={ping}, using {clamped}");
    }
    HANDSHAKE_TIMEOUT_MS.store(
        env_ms(
            "WS_HANDSHAKE_TIMEOUT_MS",
            DEFAULT_HANDSHAKE_TIMEOUT_MS,
            (MIN_KNOB_MS, MAX_TIMEOUT_MS),
        ),
        Ordering::SeqCst,
    );
    PING_INTERVAL_MS.store(ping, Ordering::SeqCst);
    SILENCE_TIMEOUT_MS.store(clamped, Ordering::SeqCst);
    // The applied values are named, so a value that fell back to the default
    // is visible in the log and not only in the warn line above.
    log::info!(
        "Websocket timing: handshake {} ms, ping {} ms, silence {} ms",
        HANDSHAKE_TIMEOUT_MS.load(Ordering::SeqCst),
        ping,
        clamped
    );
}

fn env_ms(name: &str, default: u64, range: (u64, u64)) -> u64 {
    knob_ms(name, get_arg_opt(name).as_deref(), default, range)
}

/// One knob value: unset keeps the default silently, an unparseable value
/// and a value outside the range fall back to the default with one warn line.
fn knob_ms(name: &str, raw: Option<&str>, default: u64, range: (u64, u64)) -> u64 {
    let Some(raw) = raw else {
        return default;
    };
    let Some(value) = parse_ms(raw) else {
        log::warn!("Invalid {name}={raw}, falling back to the default {default}");
        return default;
    };
    if value < range.0 || value > range.1 {
        log::warn!(
            "Out of range {name}={raw} (allowed {}..={} ms), falling back to the default {default}",
            range.0,
            range.1
        );
        return default;
    }
    value
}

/// A positive number of milliseconds; zero and anything else is not a value.
fn parse_ms(raw: &str) -> Option<u64> {
    match raw.parse::<u64>() {
        Ok(value) if value > 0 => Some(value),
        _ => None,
    }
}

/// A leg that may stay silent for less than two probes would be dropped
/// before it could answer the first one. Twice the interval saturates: an
/// interval near the top of the range must not wrap the timeout below it.
fn clamp_silence(ping: u64, silence: u64) -> u64 {
    silence.max(ping.saturating_mul(2))
}

/// Deadline for completing the websocket upgrade; slowloris protection.
pub fn handshake_timeout_ms() -> u64 {
    HANDSHAKE_TIMEOUT_MS.load(Ordering::SeqCst)
}

/// Tracks whether a post-handshake websocket leg is still alive: every inbound
/// frame proves liveness, a quiet leg is pinged, and a leg that stays silent
/// past the deadline is dead.
pub struct Liveness {
    last_inbound: Instant,
}

impl Liveness {
    pub fn new() -> Self {
        Self {
            last_inbound: Instant::now(),
        }
    }

    /// Any inbound frame, control frames included, keeps the leg alive.
    pub fn inbound(&mut self) {
        self.last_inbound = Instant::now();
    }

    /// Resolves once a quiet leg is due for its next keepalive probe.
    pub async fn tick(&self) {
        sleep(PING_INTERVAL_MS.load(Ordering::SeqCst) as f32 / 1000.).await;
    }

    /// True once nothing arrived for longer than the silence deadline.
    pub fn is_dead(&self) -> bool {
        self.last_inbound.elapsed()
            >= Duration::from_millis(SILENCE_TIMEOUT_MS.load(Ordering::SeqCst))
    }
}

// `Instant` has no default, so the derive cannot stand in for `new`.
impl Default for Liveness {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
