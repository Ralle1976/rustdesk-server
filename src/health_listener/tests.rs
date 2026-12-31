use super::*;
use hbb_common::tokio::{io::AsyncReadExt, io::AsyncWriteExt, net::TcpStream};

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

async fn exchange(client: &mut TcpStream, request: &str) -> String {
    client.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    client.read_to_end(&mut raw).await.unwrap();
    String::from_utf8(raw).unwrap()
}

#[test]
fn only_the_two_health_routes_are_served() {
    for (head, served) in [
        ("GET /healthz HTTP/1.1\r\nHost: local\r\n\r\n", Route::Healthz),
        ("GET /healthz\n\n", Route::Healthz),
        ("GET /readyz HTTP/1.1\r\n\r\n", Route::Readyz),
        ("POST /healthz HTTP/1.1\r\n\r\n", Route::NotFound),
        ("GET /healthz?x=1 HTTP/1.1\r\n\r\n", Route::NotFound),
        ("GET / HTTP/1.1\r\n\r\n", Route::NotFound),
        ("GET /metrics HTTP/1.1\r\n\r\n", Route::NotFound),
    ] {
        assert_eq!(route(head.as_bytes()), served, "{head:?}");
    }
}

#[test]
fn health_answers_ok_and_readiness_follows_the_state() {
    runtime().block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        set_ready(true);

        let (mut client, server) = pair(&listener).await;
        hbb_common::tokio::spawn(async move { answer(server).await });
        let raw = exchange(&mut client, "GET /healthz HTTP/1.1\r\n\r\n").await;
        assert_eq!(
            raw,
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\n\
             Content-Length: 3\r\nConnection: close\r\n\r\nok\n"
        );

        let (mut client, server) = pair(&listener).await;
        hbb_common::tokio::spawn(async move { answer(server).await });
        let raw = exchange(&mut client, "GET /readyz HTTP/1.1\r\n\r\n").await;
        assert_eq!(
            raw,
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\n\
             Content-Length: 6\r\nConnection: close\r\n\r\nready\n"
        );

        // Not ready: the relay drains, so it accepts no new sessions.
        set_ready(false);
        let (mut client, server) = pair(&listener).await;
        hbb_common::tokio::spawn(async move { answer(server).await });
        let raw = exchange(&mut client, "GET /readyz HTTP/1.1\r\n\r\n").await;
        assert_eq!(
            raw,
            "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain; charset=utf-8\r\n\
             Content-Length: 10\r\nConnection: close\r\n\r\nnot ready\n"
        );
        set_ready(true);

        // Everything else is a 404 with an empty body.
        let (mut client, server) = pair(&listener).await;
        hbb_common::tokio::spawn(async move { answer(server).await });
        let raw = exchange(&mut client, "GET /metrics HTTP/1.1\r\n\r\n").await;
        assert_eq!(
            raw,
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    });
}
