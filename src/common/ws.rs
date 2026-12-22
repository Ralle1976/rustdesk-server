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
    let mut silence = env_ms("WS_SILENCE_TIMEOUT_MS", DEFAULT_SILENCE_TIMEOUT_MS);
    // A leg that may stay silent for less than two probes would be dropped
    // before it could answer the first one.
    if silence < ping * 2 {
        let clamped = ping * 2;
        log::warn!("WS_SILENCE_TIMEOUT_MS={silence} is below twice WS_PING_INTERVAL_MS={ping}, using {clamped}");
        silence = clamped;
    }
    HANDSHAKE_TIMEOUT_MS.store(
        env_ms("WS_HANDSHAKE_TIMEOUT_MS", DEFAULT_HANDSHAKE_TIMEOUT_MS),
        Ordering::SeqCst,
    );
    PING_INTERVAL_MS.store(ping, Ordering::SeqCst);
    SILENCE_TIMEOUT_MS.store(silence, Ordering::SeqCst);
}

fn env_ms(name: &str, default: u64) -> u64 {
    match get_arg_opt(name) {
        None => default,
        Some(raw) => match raw.parse::<u64>() {
            Ok(value) if value > 0 => value,
            _ => {
                log::warn!("Invalid {name}={raw}, falling back to the default {default}");
                default
            }
        },
    }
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
