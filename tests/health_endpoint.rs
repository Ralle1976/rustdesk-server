//! Real-binary acceptance checks for the health and readiness routes
//! (SPEC_WALL §8.3): the relay's own state on both servers, the drain effect
//! on the readiness route and the 404 discipline of the health surface.

mod common;
#[path = "common/hbbs.rs"]
mod hbbs;
#[path = "common/protocol.rs"]
mod protocol;

use hbbs::*;

#[test]
fn the_relay_answers_the_health_routes() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run_relay());
}

async fn run_relay() {
    let health_port = common::free_loopback_port();
    let health_port_text = health_port.to_string();
    let mut relay = common::start_hbbr_env(&[
        ("HEALTH_PORT", health_port_text.as_str()),
        ("METRICS_PORT", "0"),
    ])
    .await;

    // Liveness: the relay serves.
    let raw = common::http_get(
        health_port,
        "GET /healthz HTTP/1.1\r\nHost: local\r\n\r\n",
    )
    .await;
    assert!(
        raw.starts_with("HTTP/1.1 200 OK\r\n"),
        "the liveness route did not answer 200: {raw}"
    );
    assert!(raw.ends_with("ok\n"), "wrong liveness body: {raw}");

    // Readiness: the relay accepts new work.
    let raw = common::http_get(
        health_port,
        "GET /readyz HTTP/1.1\r\nHost: local\r\n\r\n",
    )
    .await;
    assert!(
        raw.starts_with("HTTP/1.1 200 OK\r\n"),
        "the readiness route did not answer 200: {raw}"
    );
    assert!(raw.ends_with("ready\n"), "wrong readiness body: {raw}");

    // While the relay drains it takes no new sessions: the readiness route
    // says so, the liveness route still answers.
    let out = common::console_query(relay.addr.port(), "drain on").await;
    assert_eq!(out, "DRAINING: on\n");
    let raw = common::http_get(
        health_port,
        "GET /readyz HTTP/1.1\r\nHost: local\r\n\r\n",
    )
    .await;
    assert!(
        raw.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
        "the draining relay answered the readiness route with 200: {raw}"
    );
    let raw = common::http_get(
        health_port,
        "GET /healthz HTTP/1.1\r\nHost: local\r\n\r\n",
    )
    .await;
    assert!(
        raw.starts_with("HTTP/1.1 200 OK\r\n"),
        "the draining relay stopped answering the liveness route: {raw}"
    );

    // Draining off: ready again.
    let out = common::console_query(relay.addr.port(), "drain off").await;
    assert_eq!(out, "DRAINING: off\n");
    let raw = common::http_get(
        health_port,
        "GET /readyz HTTP/1.1\r\nHost: local\r\n\r\n",
    )
    .await;
    assert!(
        raw.starts_with("HTTP/1.1 200 OK\r\n"),
        "the relay stayed unready after the drain ended: {raw}"
    );

    // The health surface serves nothing else.
    for request in [
        "GET /metrics HTTP/1.1\r\nHost: local\r\n\r\n",
        "POST /healthz HTTP/1.1\r\nHost: local\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: local\r\n\r\n",
    ] {
        let raw = common::http_get(health_port, request).await;
        assert!(
            raw.starts_with("HTTP/1.1 404 Not Found\r\n"),
            "{request:?} was served by the health surface: {raw}"
        );
    }

    assert!(
        relay.child.try_wait().unwrap().is_none(),
        "hbbr died during the health flow"
    );
}

#[test]
fn the_rendezvous_server_answers_the_health_routes() {
    runtime().block_on(async {
        let health_port = common::free_loopback_port();
        let health_port_text = health_port.to_string();
        let _server = start_hbbs(&[("HBBS_HEALTH_PORT", health_port_text.as_str())], None).await;

        let raw = common::http_get(
            health_port,
            "GET /healthz HTTP/1.1\r\nHost: local\r\n\r\n",
        )
        .await;
        assert!(
            raw.starts_with("HTTP/1.1 200 OK\r\n"),
            "the liveness route did not answer 200: {raw}"
        );
        assert!(raw.ends_with("ok\n"), "wrong liveness body: {raw}");

        // The rendezvous server has no drain mode: it is always ready.
        let raw = common::http_get(
            health_port,
            "GET /readyz HTTP/1.1\r\nHost: local\r\n\r\n",
        )
        .await;
        assert!(
            raw.starts_with("HTTP/1.1 200 OK\r\n"),
            "the readiness route did not answer 200: {raw}"
        );
        assert!(raw.ends_with("ready\n"), "wrong readiness body: {raw}");
    });
}
