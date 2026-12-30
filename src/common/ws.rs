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

static HANDSHAKE_TIMEOUT_MS: AtomicU64 = AtomicU64::new(DEFAULT_HANDSHAKE_TIMEOUT_MS);
static PING_INTERVAL_MS: AtomicU64 = AtomicU64::new(DEFAULT_PING_INTERVAL_MS);
static SILENCE_TIMEOUT_MS: AtomicU64 = AtomicU64::new(DEFAULT_SILENCE_TIMEOUT_MS);

/// Reads the websocket timing knobs once at start-up; an unparseable value
/// keeps the documented default with one warn line.
pub fn load_from_env() {
    let ping = env_ms("WS_PING_INTERVAL_MS", DEFAULT_PING_INTERVAL_MS);
    let silence = env_ms("WS_SILENCE_TIMEOUT_MS", DEFAULT_SILENCE_TIMEOUT_MS);
    let clamped = clamp_silence(ping, silence);
    if clamped != silence {
        log::warn!("WS_SILENCE_TIMEOUT_MS={silence} is below twice WS_PING_INTERVAL_MS={ping}, using {clamped}");
    }
    HANDSHAKE_TIMEOUT_MS.store(
        env_ms("WS_HANDSHAKE_TIMEOUT_MS", DEFAULT_HANDSHAKE_TIMEOUT_MS),
        Ordering::SeqCst,
    );
    PING_INTERVAL_MS.store(ping, Ordering::SeqCst);
    SILENCE_TIMEOUT_MS.store(clamped, Ordering::SeqCst);
}

fn env_ms(name: &str, default: u64) -> u64 {
    match get_arg_opt(name) {
        None => default,
        Some(raw) => match parse_ms(&raw) {
            Some(value) => value,
            None => {
                log::warn!("Invalid {name}={raw}, falling back to the default {default}");
                default
            }
        },
    }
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
mod tests {
    use super::*;
    use hbb_common::tokio;

    #[test]
    fn parse_ms_keeps_positive_values_and_rejects_everything_else() {
        assert_eq!(parse_ms("1"), Some(1));
        assert_eq!(parse_ms("15000"), Some(15_000));
        for raw in ["0", "", "-1", "1.5", "15s", " 15000", "18446744073709551616"] {
            assert_eq!(parse_ms(raw), None, "{raw:?} must fall back to the default");
        }
    }

    #[test]
    fn clamp_silence_raises_a_short_timeout_and_keeps_a_long_one() {
        assert_eq!(clamp_silence(15_000, 10_000), 30_000);
        assert_eq!(clamp_silence(15_000, 30_000), 30_000);
        assert_eq!(clamp_silence(15_000, 45_000), 45_000);
    }

    #[test]
    fn clamp_silence_does_not_wrap_on_a_huge_ping_interval() {
        assert_eq!(clamp_silence(1 << 63, 30_000), u64::MAX);
        assert_eq!(clamp_silence(u64::MAX, 30_000), u64::MAX);
    }

    // The saturated clamp only helps if the interval also survives the
    // runtime: a far-future probe must neither fire nor panic.
    #[tokio::test]
    async fn a_huge_interval_neither_fires_nor_panics() {
        PING_INTERVAL_MS.store(u64::MAX, Ordering::SeqCst);
        SILENCE_TIMEOUT_MS.store(u64::MAX, Ordering::SeqCst);
        let liveness = Liveness::default();
        assert!(!liveness.is_dead());
        assert!(
            tokio::time::timeout(Duration::from_millis(50), liveness.tick())
                .await
                .is_err(),
            "a u64::MAX ping interval must not tick within 50 ms"
        );
    }
}
