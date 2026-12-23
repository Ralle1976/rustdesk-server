//! Real-binary proof of the `rustdesk_hbbs_*` counters: every rendezvous
//! request lands in exactly one series and nothing else moves.
mod common;
#[path = "common/exposition.rs"]
mod exposition;
#[path = "common/hbbs.rs"]
mod hbbs;
#[path = "common/protocol.rs"]
mod protocol;

use exposition::*;
use hbb_common::{
    rendezvous_proto::{punch_hole_response, rendezvous_message, OnlineRequest, RendezvousMessage},
    tokio::net::UdpSocket,
};
use hbbs::*;
use protocol::*;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use tempfile::TempDir;

#[test]
fn requests_land_in_exactly_one_series() {
    runtime().block_on(async {
        let metrics_port = common::free_loopback_port();
        let server = start_hbbs(
            &[("HBBS_METRICS_PORT", &metrics_port.to_string())],
            Some(KEY),
        )
        .await;
        let metrics = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), metrics_port);
        let rendezvous = server.addr();

        // The built-in keep-alive loop registers its peer once per second.
        hbb_common::sleep(2.5).await;
        assert_eq!(
            values(&scrape(metrics).await),
            [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            "keep-alive registrations leaked into a counter or into peers_online"
        );

        // A peer enters the server's memory with its key, not with a plain
        // registration.
        let loop_peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        udp_roundtrip(&loop_peer, rendezvous, &register_peer("looppeer01")).await;
        register_pk_ok(&loop_peer, rendezvous, "looppeer01").await;
        // RegisterPk over tcp is answered as unsupported, but it is still a
        // request received.
        tcp_roundtrip(
            &mut framed_connect(rendezvous).await,
            &register_pk("tcppeer001"),
        )
        .await;
        // An online lookup finds the peer.
        let nat = SocketAddr::new(common::non_loopback_ipv4(), server.port - 1);
        let mut lookup = framed_connect(nat).await;
        let mut request = RendezvousMessage::new();
        request.set_online_request(OnlineRequest {
            id: "status-caller".to_owned(),
            peers: vec!["looppeer01".to_owned()],
            ..Default::default()
        });
        match tcp_roundtrip(&mut lookup, &request).await.union {
            Some(rendezvous_message::Union::OnlineResponse(response)) => assert!(
                response
                    .states
                    .first()
                    .is_some_and(|state| state & 0x80 != 0),
                "the peer is not online: {response:?}"
            ),
            other => panic!("unexpected reply to the online request: {other:?}"),
        }
        // An unknown peer is refused on the asking socket ...
        let mut control = framed_connect(rendezvous).await;
        let unknown = punch_hole("nobody00001", KEY);
        let reply = tcp_roundtrip(&mut control, &unknown).await;
        assert!(matches!(
            reply.union,
            Some(rendezvous_message::Union::PunchHoleResponse(_))
        ));
        // ... a loopback peer asked for from loopback gets its local address
        // instead of a punch.
        send_frame(&mut control, &punch_hole("looppeer01", KEY)).await;
        assert!(matches!(
            recv_udp(&loop_peer).await.union,
            Some(rendezvous_message::Union::FetchLocalAddr(_))
        ));
        // Relay requests are not answered on the asking socket.
        send_frame(
            &mut framed_connect(rendezvous).await,
            &request_relay("nobody00001", "relay-uuid-0001"),
        )
        .await;
        send_frame(
            &mut framed_connect(rendezvous).await,
            &request_relay("looppeer01", "not a uuid"),
        )
        .await;
        wait_for_sample(metrics, &labelled(RELAY, "not_found"), 1).await;
        wait_for_sample(metrics, &labelled(RELAY, "invalid_uuid"), 1).await;
        // The gauge is resampled once per second.
        wait_for_sample(metrics, "rustdesk_hbbs_peers_online", 1).await;

        let body = scrape(metrics).await;
        assert_eq!(series(&body), all_series());
        assert_eq!(values(&body), [1, 1, 1, 0, 1, 1, 0, 0, 1, 2, 0, 1, 1]);
    });
}

/// The outcomes that need a peer on another address and a refused key.
#[test]
fn punch_and_relay_outcomes_for_a_peer_on_another_address() {
    runtime().block_on(async {
        let metrics_port = common::free_loopback_port();
        let server = start_hbbs(
            &[("HBBS_METRICS_PORT", &metrics_port.to_string())],
            Some(KEY),
        )
        .await;
        let metrics = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), metrics_port);
        let rendezvous = server.addr();

        let lan_peer = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.unwrap();
        let via_lan = SocketAddr::new(common::non_loopback_ipv4(), server.port);
        udp_roundtrip(&lan_peer, via_lan, &register_peer("lanpeer001")).await;
        register_pk_ok(&lan_peer, via_lan, "lanpeer001").await;

        // A wrong licence key is refused on the asking socket ...
        let refused = punch_hole("lanpeer001", "wrong-key");
        let reply = tcp_roundtrip(&mut framed_connect(rendezvous).await, &refused).await;
        assert!(matches!(
            reply.union,
            Some(rendezvous_message::Union::PunchHoleResponse(_))
        ));
        // ... the right one asks a peer on another address to punch.
        send_frame(
            &mut framed_connect(rendezvous).await,
            &punch_hole("lanpeer001", KEY),
        )
        .await;
        assert!(matches!(
            recv_udp(&lan_peer).await.union,
            Some(rendezvous_message::Union::PunchHole(_))
        ));
        // A relay request for a registered peer is forwarded to it.
        send_frame(
            &mut framed_connect(rendezvous).await,
            &request_relay("lanpeer001", "relay-uuid-0002"),
        )
        .await;
        assert!(matches!(
            recv_udp(&lan_peer).await.union,
            Some(rendezvous_message::Union::RequestRelay(_))
        ));
        wait_for_sample(metrics, &labelled(RELAY, "forwarded"), 1).await;
        // The gauge is resampled once per second.
        wait_for_sample(metrics, "rustdesk_hbbs_peers_online", 1).await;

        let body = scrape(metrics).await;
        assert_eq!(series(&body), all_series());
        assert_eq!(values(&body), [1, 0, 1, 1, 0, 0, 0, 1, 1, 1, 1, 0, 0]);
    });
}

/// The `offline` outcome, reached without waiting out the 30 s registration
/// timeout: a peer the restarted server no longer holds in memory is read back
/// from the database with an already expired registration time, so the same
/// branch that times out a live registration answers it. The `peers_online`
/// gauge agrees: that peer is in memory and not online.
#[test]
fn a_peer_the_restarted_server_does_not_hold_is_offline() {
    runtime().block_on(async {
        let dir = TempDir::new().unwrap();
        let metrics_port = common::free_loopback_port();
        let port_text = metrics_port.to_string();
        let envs = [("HBBS_METRICS_PORT", port_text.as_str())];

        let first = start_hbbs_in(dir.path(), &envs, Some(KEY)).await;
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        udp_roundtrip(&peer, first.addr(), &register_peer("offlinepe1")).await;
        register_pk_ok(&peer, first.addr(), "offlinepe1").await;
        drop(first);

        // Same database, fresh process: the registration survives, the peer
        // entry does not.
        let second = start_hbbs_in(dir.path(), &envs, Some(KEY)).await;
        let reply = tcp_roundtrip(
            &mut framed_connect(second.addr()).await,
            &punch_hole("offlinepe1", KEY),
        )
        .await;
        match reply.union {
            Some(rendezvous_message::Union::PunchHoleResponse(response)) => assert_eq!(
                response.failure.enum_value(),
                Ok(punch_hole_response::Failure::OFFLINE),
                "unexpected failure: {response:?}"
            ),
            other => panic!("unexpected reply to the punch-hole request: {other:?}"),
        }

        // The lookup put the peer back into memory; one sampling interval
        // later the gauge has seen it.
        hbb_common::sleep(1.5).await;
        let metrics = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), metrics_port);
        let body = scrape(metrics).await;
        assert_eq!(series(&body), all_series());
        assert_eq!(values(&body), [1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    });
}
