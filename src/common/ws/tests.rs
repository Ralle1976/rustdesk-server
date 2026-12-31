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

#[test]
fn the_ping_ceiling_stays_below_the_silence_ceiling() {
    // The silence deadline is raised to twice the ping interval, so a ping
    // interval at its ceiling must not push the silence deadline out of its
    // own range (SPEC_WALL §8.2). Both values are constants, so the
    // comparison is hidden from the optimizer: the guard is the point, not a
    // runtime computation.
    let ping_ceiling = std::hint::black_box(MAX_PING_INTERVAL_MS);
    assert!(ping_ceiling * 2 <= MAX_TIMEOUT_MS);
}

#[test]
fn a_value_outside_the_range_is_not_a_value() {
    let ping = (MIN_KNOB_MS, MAX_PING_INTERVAL_MS);
    assert_eq!(
        knob_ms(
            "WS_PING_INTERVAL_MS",
            Some("60000"),
            DEFAULT_PING_INTERVAL_MS,
            ping
        ),
        60_000
    );
    for out_of_range in ["60001", "99", "0", "abc", ""] {
        assert_eq!(
            knob_ms(
                "WS_PING_INTERVAL_MS",
                Some(out_of_range),
                DEFAULT_PING_INTERVAL_MS,
                ping
            ),
            DEFAULT_PING_INTERVAL_MS,
            "{out_of_range:?} must fall back to the default"
        );
    }
    let timeout = (MIN_KNOB_MS, MAX_TIMEOUT_MS);
    assert_eq!(
        knob_ms(
            "WS_SILENCE_TIMEOUT_MS",
            Some("300000"),
            DEFAULT_SILENCE_TIMEOUT_MS,
            timeout
        ),
        300_000
    );
    assert_eq!(
        knob_ms(
            "WS_SILENCE_TIMEOUT_MS",
            Some("300001"),
            DEFAULT_SILENCE_TIMEOUT_MS,
            timeout
        ),
        DEFAULT_SILENCE_TIMEOUT_MS
    );
    assert_eq!(
        knob_ms(
            "WS_HANDSHAKE_TIMEOUT_MS",
            None,
            DEFAULT_HANDSHAKE_TIMEOUT_MS,
            timeout
        ),
        DEFAULT_HANDSHAKE_TIMEOUT_MS
    );
}

#[test]
fn the_bounds_keep_the_keepalive_test_timings_valid() {
    // The keepalive integration test injects these values, so the bounds
    // must accept them (docs/ACCEPTANCE_TESTS.md, checks W1-W9).
    let ping = (MIN_KNOB_MS, MAX_PING_INTERVAL_MS);
    let timeout = (MIN_KNOB_MS, MAX_TIMEOUT_MS);
    assert_eq!(
        knob_ms(
            "WS_PING_INTERVAL_MS",
            Some("100"),
            DEFAULT_PING_INTERVAL_MS,
            ping
        ),
        100
    );
    assert_eq!(
        knob_ms(
            "WS_SILENCE_TIMEOUT_MS",
            Some("400"),
            DEFAULT_SILENCE_TIMEOUT_MS,
            timeout
        ),
        400
    );
    assert_eq!(
        knob_ms(
            "WS_HANDSHAKE_TIMEOUT_MS",
            Some("400"),
            DEFAULT_HANDSHAKE_TIMEOUT_MS,
            timeout
        ),
        400
    );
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
