//! The health surface of the fork's shared HTTP transport (SPEC_WALL §8.3).
//!
//! A listener of its own that answers two routes and nothing else:
//! `GET /healthz` while the server serves, `GET /readyz` while the server
//! accepts new work. It is a separate listener because the metrics endpoint
//! can be switched off, and because a wider metrics bind would publish the
//! unauthenticated exposition with it.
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
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether the server accepts new work. The relay clears it while it drains
/// (SPEC_WALL §8.3); the rendezvous server is always ready.
static READY: AtomicBool = AtomicBool::new(true);

/// Publishes the readiness state the health surface answers. The rendezvous
/// server has no drain mode and never publishes one, so the setter is unused
/// in that binary.
#[allow(dead_code)]
pub(crate) fn set_ready(ready: bool) {
    READY.store(ready, Ordering::SeqCst);
}

/// Starts the health endpoint: loopback-only by default, the port knob `0`
/// disables it, the bind knob overrides the address. A bind failure is
/// fail-soft: an auxiliary surface must never take the server down.
pub(crate) async fn start(port_env: &str, default_port: usize, bind_env: &str, owner: &str) {
    let Some(addr) = http_listener::bind_addr(port_env, default_port, bind_env, "Health").await
    else {
        return;
    };
    let listener = match TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(err) => {
            log::warn!("Health listener on {addr} failed: {err}; {owner} keeps serving without it");
            return;
        }
    };
    log::info!("Listening on tcp {addr} for health");
    tokio::spawn(http_listener::serve(listener, |stream| {
        Box::pin(answer(stream))
    }));
}

async fn answer(mut stream: TcpStream) {
    let Ok(Some(head)) = timeout(
        http_listener::READ_TIMEOUT_MS,
        http_listener::read_head(&mut stream),
    )
    .await
    else {
        return;
    };
    let response = match route(&head) {
        Route::Healthz => http_listener::http_response(200, "text/plain; charset=utf-8", "ok\n"),
        Route::Readyz if READY.load(Ordering::SeqCst) => {
            http_listener::http_response(200, "text/plain; charset=utf-8", "ready\n")
        }
        Route::Readyz => http_listener::http_response(503, "text/plain; charset=utf-8", "not ready\n"),
        Route::NotFound => http_listener::not_found(),
    };
    let _ = timeout(
        http_listener::READ_TIMEOUT_MS,
        stream.write_all(&response),
    )
    .await;
    let _ = stream.shutdown().await;
}

/// The routes the health surface serves.
#[derive(Debug, PartialEq)]
enum Route {
    Healthz,
    Readyz,
    NotFound,
}

/// Only `GET /healthz` and `GET /readyz` are served; every other method or
/// path is a 404, exactly as on the metrics surface.
fn route(head: &[u8]) -> Route {
    let text = String::from_utf8_lossy(head);
    let mut parts = text.lines().next().unwrap_or_default().split_whitespace();
    if parts.next() != Some("GET") {
        return Route::NotFound;
    }
    match parts.next() {
        Some("/healthz") => Route::Healthz,
        Some("/readyz") => Route::Readyz,
        _ => Route::NotFound,
    }
}
