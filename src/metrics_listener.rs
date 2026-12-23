//! The metrics listener shared by hbbs and hbbr (SPEC_WALL §2.4/§2.4b),
//! hardened like the relay's: bounded request head, bounded connections, read
//! deadline, one request per connection. The exposition itself is rendered by
//! the caller, which is why the render step may be async.
#[cfg(test)]
mod tests;

use hbb_common::{
    log, sleep, timeout,
    tokio::{
        self,
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        sync::Semaphore,
    },
};
use std::{
    future::Future,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
};

const METRICS_HEAD_MAX: usize = 2 << 10;
const METRICS_MAX_CONNECTIONS: usize = 8;
const METRICS_READ_TIMEOUT_MS: u64 = 10_000;

/// Starts the listener named by `port_env` and `bind_env`: an unset or invalid
/// value keeps its documented default, port `0` disables the endpoint and wins
/// over the bind address. A bind failure is fail-soft, an auxiliary surface
/// must never take the server down; `owner` names that server in the warn line.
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
    let port = parse_port(
        port_env,
        crate::common::get_arg_opt(port_env).as_deref(),
        default_port,
    );
    if port == 0 {
        log::info!("Metrics endpoint disabled ({port_env}=0)");
        return;
    }
    let bind = parse_ip(
        bind_env,
        crate::common::get_arg_opt(bind_env).as_deref(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let addr = SocketAddr::new(bind, port as u16);
    match TcpListener::bind(addr).await {
        Ok(listener) => {
            log::info!("Listening on tcp {addr} for metrics");
            tokio::spawn(serve(listener, render));
        }
        Err(err) => {
            log::warn!("Metrics listener on {addr} failed: {err}; {owner} keeps serving without it")
        }
    }
}

/// An unset knob keeps the default silently; an invalid or out-of-range value
/// falls back to the documented default with exactly one warn line.
fn parse_port(name: &str, raw: Option<&str>, default: usize) -> usize {
    match raw {
        None => default,
        Some(raw) => match raw.parse::<usize>() {
            Ok(port) if port <= 65535 => port,
            _ => {
                log::warn!("Invalid {name}={raw}, falling back to the default {default}");
                default
            }
        },
    }
}

fn parse_ip(name: &str, raw: Option<&str>, default: IpAddr) -> IpAddr {
    match raw {
        None => default,
        Some(raw) => match raw.parse() {
            Ok(ip) => ip,
            Err(_) => {
                log::warn!("Invalid {name}={raw}, falling back to the default {default}");
                default
            }
        },
    }
}

async fn serve<F, Fut>(listener: TcpListener, render: F)
where
    F: Fn() -> Fut + Copy + Send + 'static,
    Fut: Future<Output = String> + Send + 'static,
{
    let permits = Arc::new(Semaphore::new(METRICS_MAX_CONNECTIONS));
    loop {
        match listener.accept().await {
            Ok((stream, _addr)) => match permits.clone().try_acquire_owned() {
                Ok(permit) => {
                    tokio::spawn(async move {
                        let _permit = permit;
                        answer(stream, render, METRICS_READ_TIMEOUT_MS).await;
                    });
                }
                // Excess connections are closed at once (SPEC_WALL §2.4).
                Err(_) => drop(stream),
            },
            Err(err) => {
                log::warn!("Metrics listener accept failed: {err}");
                sleep(0.1).await;
            }
        }
    }
}

async fn answer<F, Fut>(mut stream: TcpStream, render: F, read_timeout_ms: u64)
where
    F: Fn() -> Fut + Send + 'static,
    Fut: Future<Output = String> + Send + 'static,
{
    let Ok(Some(head)) = timeout(read_timeout_ms, read_head(&mut stream)).await else {
        return;
    };
    let response = if metrics_request(&head) {
        let body = render().await;
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(body.as_bytes());
        response
    } else {
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
    };
    let _ = timeout(read_timeout_ms, stream.write_all(&response)).await;
    let _ = stream.shutdown().await;
}

/// Reads the request line plus headers, capped at `METRICS_HEAD_MAX` bytes.
/// An incomplete head is closed by the caller's read deadline.
async fn read_head(stream: &mut TcpStream) -> Option<Vec<u8>> {
    let mut buf: Vec<u8> = Vec::with_capacity(256);
    let mut chunk = [0u8; 256];
    loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 || buf.len() >= METRICS_HEAD_MAX {
            return None;
        }
        let room = METRICS_HEAD_MAX - buf.len();
        buf.extend_from_slice(&chunk[..n.min(room)]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.windows(2).any(|w| w == b"\n\n") {
            return Some(buf);
        }
    }
}

/// Only `GET /metrics` is served; every other method or path is a 404.
fn metrics_request(head: &[u8]) -> bool {
    let text = String::from_utf8_lossy(head);
    let mut parts = text.lines().next().unwrap_or_default().split_whitespace();
    parts.next() == Some("GET") && parts.next() == Some("/metrics")
}
