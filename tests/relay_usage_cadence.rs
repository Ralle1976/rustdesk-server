//! The live traffic views follow a session that has gone quiet: after one
//! burst and then no further packet, `sessions` and `usage` carry the bytes
//! within about a second. Before, the accounting only ran after a loop pass,
//! and a quiet session got one every three seconds.

use std::time::{Duration, Instant};

use hbb_common::{
    futures_util::stream::StreamExt,
    timeout,
    tokio::{io::AsyncWriteExt, net::TcpStream},
};
use tokio_tungstenite::WebSocketStream;

mod common;

const FRAME: usize = 64 * 1024;
const FRAMES: usize = 4;

/// Sends the burst and waits until every byte reached the other leg, so no
/// later packet can carry the accounting.
async fn burst(ws: &mut WebSocketStream<TcpStream>, tcp: &mut TcpStream) {
    let mut wire = Vec::new();
    for _ in 0..FRAMES {
        wire.extend_from_slice(&common::framed(&vec![0u8; FRAME]));
    }
    tcp.write_all(&wire).await.unwrap();
    let mut received = 0;
    while received < FRAME * FRAMES {
        let got = timeout(5_000, ws.next())
            .await
            .expect("the relay stopped forwarding the burst")
            .expect("the relay dropped the leg on the burst")
            .unwrap();
        received += got.into_data().len();
    }
    assert_eq!(received, FRAME * FRAMES, "the burst was extended");
}

#[test]
fn a_quiet_session_shows_its_bytes_within_two_seconds() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let relay = common::start_hbbr_env(&[]).await;
    let port = relay.addr.port();
    let host = relay.addr.ip();
    let redact = |text: &str| text.replace(&host.to_string(), "<host>");
    let (mut ws, mut tcp) = common::pair(&relay, "cadence-1", "cadence-ws", "cadence-tcp").await;
    burst(&mut ws, &mut tcp).await;

    // Two seconds is half the old period: the view must not wait for it.
    let waited = Instant::now();
    let mut shown = None;
    while waited.elapsed() < Duration::from_millis(2_000) {
        let sessions = common::console_query(port, "sessions").await;
        if let Some(line) = sessions
            .lines()
            .find(|line| line.contains("<->") && line.contains("0.25MB"))
        {
            shown = Some(line.to_owned());
            break;
        }
        hbb_common::sleep(0.1).await;
    }
    let line = match shown {
        Some(line) => line,
        None => {
            let sessions = common::console_query(port, "sessions").await;
            panic!("the live view never showed the burst: {}", redact(&sessions))
        }
    };
    assert!(
        line.contains("0.25MB"),
        "the live view did not carry the burst: {}",
        redact(&line)
    );

    // The usage ranking lists the sending leg with the same total (its key
    // keeps the dual-stack form `::ffff:<ip>:<port>`). The peak speed is the
    // burst and it is cumulative, so it stays readable once the burst window
    // is over — unlike the current speed, which a slow poll can miss.
    let usage = common::console_query(port, "usage").await;
    let ranked = usage
        .lines()
        .find(|line| line.contains("0.25MB"))
        .unwrap_or_else(|| panic!("usage does not rank the burst: {}", redact(&usage)));
    assert!(
        ranked.contains(&host.to_string()),
        "the usage row is not keyed by the sending leg: {}",
        redact(ranked)
    );
    let peak = ranked
        .split_whitespace()
        .nth(3)
        .and_then(|value| value.trim_end_matches("kb/s").parse::<u64>().ok())
        .unwrap_or_else(|| panic!("the usage row has no peak speed: {}", redact(ranked)));
    assert!(
        peak > 0,
        "the burst left the peak speed at zero: {}",
        redact(ranked)
    );
}
