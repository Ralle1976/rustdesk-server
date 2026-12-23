//! Real-binary proof of the hbbs metrics endpoint itself (SPEC_WALL §2.4):
//! text format 0.0.4 on loopback by default, the bind override, opt-out, and
//! a bind failure that never takes hbbs down.
mod common;
#[path = "common/exposition.rs"]
mod exposition;
#[path = "common/hbbs.rs"]
mod hbbs;
#[path = "common/protocol.rs"]
mod protocol;

use exposition::*;
use hbb_common::{
    rendezvous_proto::rendezvous_message,
    tokio::net::{TcpStream, UdpSocket},
};
use hbbs::*;
use protocol::*;
use std::net::{Ipv4Addr, SocketAddr};

/// The exposition of a freshly started server: nothing counted yet.
const FRESH: [u64; 12] = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

#[test]
fn exposition_is_text_format_004_on_loopback_by_default() {
    runtime().block_on(async {
        let metrics_port = common::free_loopback_port();
        let server = start_hbbs(&[("HBBS_METRICS_PORT", &metrics_port.to_string())], None).await;

        let raw = common::wait_for_metrics(metrics_port).await;
        assert!(
            raw.starts_with("HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4\r\n"),
            "{raw}"
        );
        let (headers, body) = raw.split_once("\r\n\r\n").unwrap_or_default();
        assert!(
            headers.contains(&format!("Content-Length: {}\r\n", body.len())),
            "{headers}"
        );
        assert!(body.ends_with('\n') && !body.ends_with("\n\n"));
        for (name, kind) in [
            ("rustdesk_build_info", "gauge"),
            ("rustdesk_hbbs_online_requests_total", "counter"),
            ("rustdesk_hbbs_punch_requests_total", "counter"),
            ("rustdesk_hbbs_register_peer_total", "counter"),
            ("rustdesk_hbbs_register_pk_total", "counter"),
            ("rustdesk_hbbs_relay_requests_total", "counter"),
        ] {
            assert!(body.contains(&format!("# HELP {name} ")), "{name}");
            assert!(body.contains(&format!("# TYPE {name} {kind}\n")), "{name}");
        }
        assert_eq!(series(body), all_series());
        assert_eq!(values(body), FRESH);

        // Anything but GET /metrics is a 404.
        assert!(
            common::http_get(metrics_port, "POST /metrics HTTP/1.1\r\n\r\n")
                .await
                .starts_with("HTTP/1.1 404")
        );

        // The bind knob unset: loopback only, as the startup log says.
        wait_for_log(
            &server,
            &format!("Listening on tcp 127.0.0.1:{metrics_port} for metrics"),
        )
        .await;
        let outside = SocketAddr::new(common::non_loopback_ipv4(), metrics_port);
        assert!(
            TcpStream::connect(outside).await.is_err(),
            "the metrics endpoint answered on a non-loopback address"
        );
    });
}

/// `HBBS_METRICS_BIND` is the only way off loopback, so it has to be explicit.
#[test]
fn bind_override_moves_the_endpoint_off_loopback() {
    runtime().block_on(async {
        let metrics_port = common::free_loopback_port();
        let everywhere = Ipv4Addr::UNSPECIFIED.to_string();
        let _server = start_hbbs(
            &[
                ("HBBS_METRICS_PORT", &metrics_port.to_string()),
                ("HBBS_METRICS_BIND", &everywhere),
            ],
            None,
        )
        .await;
        let metrics = SocketAddr::new(common::non_loopback_ipv4(), metrics_port);
        assert_eq!(values(&scrape(metrics).await), FRESH);
    });
}

/// The endpoint is an auxiliary surface: `HBBS_METRICS_PORT=0` switches it
/// off and a port it cannot have never takes hbbs down.
#[test]
fn endpoint_is_opt_out_and_never_takes_hbbs_down() {
    runtime().block_on(async {
        let disabled = start_hbbs(&[("HBBS_METRICS_PORT", "0")], None).await;
        wait_for_log(&disabled, "Metrics endpoint disabled (HBBS_METRICS_PORT=0)").await;

        let taken = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let taken_port = taken.local_addr().unwrap().port();
        let blocked = start_hbbs(&[("HBBS_METRICS_PORT", &taken_port.to_string())], None).await;
        let log = wait_for_log(&blocked, "Metrics listener on").await;
        assert!(
            log.contains(&format!(
                "Metrics listener on 127.0.0.1:{taken_port} failed"
            )),
            "{log}"
        );
        // hbbs still answers peers after the failed bind.
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let reply = udp_roundtrip(&peer, blocked.addr(), &register_peer("still-serving")).await;
        assert!(matches!(
            reply.union,
            Some(rendezvous_message::Union::RegisterPeerResponse(_))
        ));
    });
}
