//! The shape of the `rustdesk_hbbs_*` exposition: how it is scraped, which
//! series it has and how their values are read back.
#![allow(dead_code)]

use crate::common;
use hbb_common::tokio::{io::AsyncWriteExt, net::TcpStream};
use std::net::SocketAddr;

const GET_METRICS: &str = "GET /metrics HTTP/1.1\r\nHost: local\r\nConnection: close\r\n\r\n";
pub const PUNCH: &str = "rustdesk_hbbs_punch_requests_total";
pub const RELAY: &str = "rustdesk_hbbs_relay_requests_total";

/// The exposition body served on `addr`. The listener is bound before hbbs
/// serves its first peer, so a server past its readiness probe answers.
pub async fn scrape(addr: SocketAddr) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(GET_METRICS.as_bytes()).await.unwrap();
    let raw = common::read_available(&mut stream, 5_000).await;
    assert!(raw.starts_with("HTTP/1.1 200 OK\r\n"), "not served: {raw}");
    raw.split("\r\n\r\n").nth(1).unwrap_or_default().to_owned()
}

pub fn labelled(name: &str, label: &str) -> String {
    format!("{name}{{result=\"{label}\"}}")
}

/// Waits until `series` reaches `expected`: requests hbbs does not answer on
/// the asking socket have no other completion signal.
pub async fn wait_for_sample(addr: SocketAddr, series: &str, expected: u64) {
    let sample = |body: &str| {
        body.lines()
            .find_map(|line| line.strip_prefix(series))
            .and_then(|rest| rest.strip_prefix(' '))
            .and_then(|value| value.trim().parse::<u64>().ok())
    };
    let mut last = String::new();
    for _ in 0..50 {
        last = scrape(addr).await;
        if sample(&last).is_some_and(|value| value >= expected) {
            return;
        }
        hbb_common::sleep(0.1).await;
    }
    panic!("{series} did not reach {expected} within 5s; last exposition:\n{last}");
}

/// Every series of the exposition, in order.
pub fn all_series() -> [String; 13] {
    [
        format!(
            "rustdesk_build_info{{version=\"{}\"}}",
            env!("CARGO_PKG_VERSION")
        ),
        "rustdesk_hbbs_online_requests_total".to_owned(),
        "rustdesk_hbbs_peers_online".to_owned(),
        labelled(PUNCH, "punch"),
        labelled(PUNCH, "fetch_local_addr"),
        labelled(PUNCH, "id_not_exist"),
        labelled(PUNCH, "offline"),
        labelled(PUNCH, "license_mismatch"),
        "rustdesk_hbbs_register_peer_total".to_owned(),
        "rustdesk_hbbs_register_pk_total".to_owned(),
        labelled(RELAY, "forwarded"),
        labelled(RELAY, "not_found"),
        labelled(RELAY, "invalid_uuid"),
    ]
}

/// The series of every sample line, in exposition order.
pub fn series(body: &str) -> Vec<&str> {
    body.lines()
        .filter(|line| line.starts_with("rustdesk_"))
        .map(|line| line.rsplit_once(' ').map_or(line, |(series, _)| series))
        .collect()
}

/// The value of every sample line, in exposition order.
pub fn values(body: &str) -> Vec<u64> {
    body.lines()
        .filter(|line| line.starts_with("rustdesk_"))
        .map(|line| {
            line.rsplit_once(' ')
                .and_then(|(_, value)| value.parse().ok())
                .unwrap_or_default()
        })
        .collect()
}
