use super::*;
use hbb_common::tokio::{io::AsyncReadExt, io::AsyncWriteExt, net::TcpStream};

const BODY: &str = "rustdesk_hbbs_register_peer_total 0\n";
const GET: &str = "GET /metrics HTTP/1.1\r\nHost: local\r\n\r\n";

fn runtime() -> hbb_common::tokio::runtime::Runtime {
    hbb_common::tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// One accepted connection of a throwaway listener, client side first.
async fn pair(listener: &TcpListener) -> (TcpStream, TcpStream) {
    let client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (server, _) = listener.accept().await.unwrap();
    (client, server)
}

async fn answer_in_background(server: TcpStream) -> hbb_common::tokio::task::JoinHandle<()> {
    hbb_common::tokio::spawn(async move {
        answer(server, || async { BODY.to_owned() }).await;
    })
}

async fn exchange(client: &mut TcpStream, request: &str) -> String {
    client.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    client.read_to_end(&mut raw).await.unwrap();
    String::from_utf8(raw).unwrap()
}

#[test]
fn only_get_metrics_is_served() {
    for (head, served) in [
        ("GET /metrics HTTP/1.1\r\nHost: local\r\n\r\n", true),
        ("GET /metrics\n\n", true),
        ("GET /metrics?x=1 HTTP/1.1\r\n\r\n", false),
        ("POST /metrics HTTP/1.1\r\n\r\n", false),
        ("GET / HTTP/1.1\r\n\r\n", false),
        ("GET /metricsx HTTP/1.1\r\n\r\n", false),
    ] {
        assert_eq!(metrics_request(head.as_bytes()), served, "{head:?}");
    }
}

#[test]
fn metrics_are_served_in_text_format_and_the_connection_closed() {
    runtime().block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (mut client, server) = pair(&listener).await;
        let answered = answer_in_background(server).await;
        let raw = exchange(&mut client, GET).await;
        answered.await.unwrap();
        assert_eq!(
            raw,
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
                BODY.len()
            )
        );

        // Anything but GET /metrics is a 404 with an empty body.
        let (mut client, server) = pair(&listener).await;
        let answered = answer_in_background(server).await;
        let raw = exchange(&mut client, "POST /metrics HTTP/1.1\r\n\r\n").await;
        answered.await.unwrap();
        assert_eq!(
            raw,
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    });
}
