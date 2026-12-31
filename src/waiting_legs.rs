//! The waiting-leg cap: how many legs may wait for their counterpart.
//!
//! A relay leg that arrives without a partner is parked in the waiting
//! registry until its counterpart shows up or its 30 s waiter deadline
//! passes. A client that opens legs and never completes a relay request
//! fills that registry; the cap bounds it (SPEC_WALL §8.1).
//!
//! The cap is global, not per announced client ID: the announced ID is
//! attacker-chosen text, so a per-ID cap is bypassed by rotating IDs, while
//! a global cap bounds the registry itself. The same argument rules out the
//! source address as a key — the relay trusts the forwarded headers for the
//! blocklist, so an address is spoofable too.
//!
//! What the cap does not bound: a leg that never sends a valid relay
//! request never reaches the registry, and the concurrent sessions of a
//! client that announces no ID are not counted here. Those are open gaps,
//! not solved claims.

use hbb_common::log;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// The default cap: unlimited, so the relay keeps the upstream behaviour.
const DEFAULT_CAP: usize = 0;
/// The largest cap the environment and the console accept.
pub(crate) const MAX_CAP: usize = 65535;

/// Concurrent waiting legs; `0` disables the cap.
static CAP: AtomicUsize = AtomicUsize::new(DEFAULT_CAP);
/// Legs refused because the cap was reached.
static DENIED: AtomicU64 = AtomicU64::new(0);
/// The warn latch: one warn line per "cap reached" state, so a flood with
/// rotating pair ids cannot amplify the log.
static WARNED: AtomicBool = AtomicBool::new(false);

/// Reads the knob once at start-up; an invalid value keeps the documented
/// default with one warn line.
pub(crate) fn load_from_env() {
    let cap = parse(crate::common::get_arg_opt("MAX_WAITING_LEGS").as_deref());
    CAP.store(cap, Ordering::SeqCst);
    log::info!("Waiting-leg cap: {cap}");
}

fn parse(raw: Option<&str>) -> usize {
    match raw {
        None => DEFAULT_CAP,
        Some(raw) => match raw.parse::<usize>() {
            Ok(value) if value <= MAX_CAP => value,
            _ => {
                log::warn!(
                    "Invalid MAX_WAITING_LEGS={raw}, falling back to the default {DEFAULT_CAP}"
                );
                DEFAULT_CAP
            }
        },
    }
}

/// The cap in force.
pub(crate) fn cap() -> usize {
    CAP.load(Ordering::SeqCst)
}

/// Sets the cap at runtime; the console `waitcap` command uses it.
pub(crate) fn set_cap(value: usize) {
    CAP.store(value, Ordering::SeqCst);
}

/// Whether a leg may park while `waiting` legs are already parked.
pub(crate) fn admits(waiting: usize) -> bool {
    let cap = CAP.load(Ordering::SeqCst);
    cap == 0 || waiting < cap
}

/// Counts one refusal.
pub(crate) fn count_denial() {
    DENIED.fetch_add(1, Ordering::SeqCst);
}

/// The lifetime refusals, for the metrics exposition.
pub(crate) fn denials() -> u64 {
    DENIED.load(Ordering::SeqCst)
}

/// Whether a warn line is due: one per denying state, not one per pair id.
/// A flood that rotates its pair ids therefore stays one log line.
pub(crate) fn warn_due() -> bool {
    !WARNED.swap(true, Ordering::SeqCst)
}

/// Re-arms the warn latch once a leg parked again, so the next flood warns.
pub(crate) fn rearm_warn() {
    WARNED.store(false, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unset_or_invalid_knob_keeps_the_relay_unlimited() {
        assert_eq!(parse(None), DEFAULT_CAP);
        for raw in ["abc", "-1", "65536", ""] {
            assert_eq!(parse(Some(raw)), DEFAULT_CAP, "{raw:?}");
        }
        assert_eq!(parse(Some("0")), 0);
        assert_eq!(parse(Some("65535")), 65535);
    }

    #[test]
    fn the_cap_admits_up_to_its_value() {
        CAP.store(2, Ordering::SeqCst);
        assert!(admits(0));
        assert!(admits(1));
        assert!(!admits(2));
        assert!(!admits(3));
        CAP.store(0, Ordering::SeqCst);
        assert!(admits(1_000_000));
    }

    #[test]
    fn the_warn_latch_is_armed_once_per_denying_state() {
        WARNED.store(false, Ordering::SeqCst);
        assert!(warn_due());
        assert!(!warn_due());
        rearm_warn();
        assert!(warn_due());
    }
}
