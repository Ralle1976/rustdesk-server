//! The loopback console answers a command it does not know, so a typo is never
//! read as an empty view. A connection that sends nothing still gets nothing,
//! and the upstream setters keep their documented silence.

use hbb_common::tokio::{io::AsyncWriteExt, net::TcpStream};

mod common;

/// One console connection with raw bytes; returns the complete reply.
async fn raw_query(port: u16, bytes: &[u8]) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    if !bytes.is_empty() {
        stream.write_all(bytes).await.unwrap();
    }
    common::read_available(&mut stream, 2_000).await
}

#[test]
fn an_unknown_command_is_answered_as_unknown() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let relay = common::start_hbbr_env(&[]).await;
    let port = relay.addr.port();

    // `session` is the typo an operator makes most often: its empty reply used
    // to be indistinguishable from "no sessions".
    for command in ["session", "help", "?"] {
        let reply = common::console_query(port, command).await;
        assert_eq!(
            reply,
            format!("unknown command: {command}\n"),
            "`{command}` was not answered as unknown: {reply:?}"
        );
    }

    // A readiness probe sends nothing, or whitespace only: both stay unanswered.
    for bytes in [&b""[..], &b"\n"[..], &b"  \n"[..]] {
        let reply = raw_query(port, bytes).await;
        assert!(reply.is_empty(), "a silent probe got a reply: {reply:?}");
    }

    // The fork's own command without its argument answers with its usage.
    for command in ["kill", "k"] {
        let reply = common::console_query(port, command).await;
        assert_eq!(
            reply, "usage: kill <uuid>\n",
            "`{command}` without a pair id"
        );
    }

    // The upstream setters stay silent on an unparseable argument (DESIGN.md).
    let reply = common::console_query(port, "tb abc").await;
    assert!(
        reply.is_empty(),
        "`tb abc` is documented as silent: {reply:?}"
    );
}
