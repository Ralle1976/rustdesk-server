//! Real-binary acceptance checks for the waiting-leg cap: the park-time gate,
//! the refusal counter and the console surface (SPEC_WALL §8.1).

mod common;

#[test]
fn the_waiting_cap_refuses_the_leg_beyond_it() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let metrics_port = common::free_loopback_port();
    let metrics_port_text = metrics_port.to_string();
    let mut relay = common::start_hbbr_env(&[
        ("MAX_WAITING_LEGS", "1"),
        ("METRICS_PORT", metrics_port_text.as_str()),
        ("HEALTH_PORT", "0"),
    ])
    .await;
    let port = relay.addr.port();

    // The console answers with the cap and the legs waiting under it.
    let out = common::console_query(port, "waitcap").await;
    assert_eq!(out, "waiting cap: 1\nwaiting legs: 0\n");

    // The first leg parks.
    let _ws = common::park_leg(&relay, "waitcap-pair-1", "waitcap-id-1").await;
    let out = common::wait_for_console(port, "waitcap", "waiting legs: 1").await;
    assert!(
        out.contains("waiting cap: 1"),
        "the cap is not reported: {out}"
    );

    // The second leg finds the cap reached: its socket closes at once.
    let mut refused = common::tcp_leg(&relay, "waitcap-pair-2", "waitcap-id-2").await;
    assert!(
        common::closed_by_peer(&mut refused, 3_000).await,
        "a leg beyond the cap stayed open"
    );

    // The refusal is counted, under its own reason.
    let body = common::scrape_metrics(metrics_port).await;
    assert_eq!(
        common::metric_value(
            &body,
            "rustdesk_relay_sessions_denied_total{reason=\"wait_cap\"}"
        ),
        Some(1),
        "the refusal was not counted: {body}"
    );

    // The refused leg never reaches the sessions view.
    let sessions = common::console_query(port, "sessions").await;
    assert!(
        !sessions.contains("waitcap-pair-2"),
        "a refused leg was listed: {sessions}"
    );
    assert!(
        sessions.contains("waitcap-pair-1: waiting from"),
        "the parked leg is missing: {sessions}"
    );

    // The operator raises the cap at runtime: the next leg parks.
    let out = common::console_query(port, "waitcap 2").await;
    assert!(
        out.contains("waiting cap: 2"),
        "the setter did not answer: {out}"
    );
    let _ws2 = common::park_leg(&relay, "waitcap-pair-3", "waitcap-id-3").await;
    let out = common::wait_for_console(port, "waitcap", "waiting legs: 2").await;
    assert!(
        out.contains("waiting cap: 2"),
        "the cap is not reported: {out}"
    );

    // An invalid argument answers the current state unchanged.
    for cmd in ["waitcap abc", "waitcap 70000", "waitcap -1"] {
        let out = common::console_query(port, cmd).await;
        assert!(
            out.contains("waiting cap: 2"),
            "{cmd} changed the cap: {out}"
        );
    }

    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died during the waiting-cap flow"
    );
}

#[test]
fn the_waiting_cap_is_off_by_default() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run_unlimited());
}

async fn run_unlimited() {
    let mut relay = common::start_hbbr_env(&[("METRICS_PORT", "0"), ("HEALTH_PORT", "0")]).await;
    let port = relay.addr.port();

    let out = common::console_query(port, "waitcap").await;
    assert_eq!(out, "waiting cap: 0\nwaiting legs: 0\n");

    // Without a cap, several legs wait at the same time.
    let _ws = common::park_leg(&relay, "waitcap-free-1", "waitcap-free-id-1").await;
    let _ws2 = common::park_leg(&relay, "waitcap-free-2", "waitcap-free-id-2").await;
    let out = common::wait_for_console(port, "waitcap", "waiting legs: 2").await;
    assert!(
        out.contains("waiting cap: 0"),
        "the default cap is not unlimited: {out}"
    );

    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died during the unlimited flow"
    );
}
