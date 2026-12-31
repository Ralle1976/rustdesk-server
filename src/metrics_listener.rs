//! The metrics surface of the fork's shared HTTP transport (SPEC_WALL
//! §2.4/§2.4b). The transport rules live in `crate::http_listener`; this
//! module owns what the metrics endpoint answers: the exposition and
//! nothing else.
#[cfg(test)]
mod tests;

use crate::http_listener;
use hbb_common::{
    log, timeout,
    tokio::{
        self,
        io::AsyncWriteExt,
        net::{TcpListener, TcpStream},
    },
};
use std::future::Future;

/// Starts the metrics endpoint: loopback-only by default, `METRICS_PORT=0`
/// disables it, `METRICS_BIND` overrides the address. A bind failure is
/// fail-soft: an auxiliary surface must never take the server down.
pub(crate) async fn start<F, Fut>(
    port_env: &str,
    default_port: usize,
    bind_env: &str,
    owner: &str,
    render: F,
) where
    F: Fn() -> Fut + Copy + Send + 'static,
    Fut: Future<Output = String> + Send + 'static,
{
    let Some(addr) = http_listener::bind_addr(port_env, default_port, bind_env, "Metrics").await
    else {
        return;
    };
    let listener = match TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(err) => {
            log::warn!(
                "Metrics listener on {addr} failed: {err}; {owner} keeps serving without it"
            );
            return;
        }
    };
    log::info!("Listening on tcp {addr} for metrics");
    tokio::spawn(http_listener::serve(listener, move |stream| {
        Box::pin(answer(stream, render))
    }));
}

async fn answer<F, Fut>(mut stream: TcpStream, render: F)
where
    F: Fn() -> Fut + Send + 'static,
    Fut: Future<Output = String> + Send + 'static,
{
    let Ok(Some(head)) = timeout(
        http_listener::READ_TIMEOUT_MS,
        http_listener::read_head(&mut stream),
    )
    .await
    else {
        return;
    };
    let response = if metrics_request(&head) {
        let body = render().await;
        http_listener::http_response(200, "text/plain; version=0.0.4", &body)
    } else {
        http_listener::not_found()
    };
    let _ = timeout(
        http_listener::READ_TIMEOUT_MS,
        stream.write_all(&response),
    )
    .await;
    let _ = stream.shutdown().await;
}

/// Only `GET /metrics` is served; every other method or path is a 404.
fn metrics_request(head: &[u8]) -> bool {
    let text = String::from_utf8_lossy(head);
    let mut parts = text.lines().next().unwrap_or_default().split_whitespace();
    parts.next() == Some("GET") && parts.next() == Some("/metrics")
}
