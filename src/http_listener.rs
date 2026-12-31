//! The hardened HTTP transport the fork's HTTP surfaces share
//! (SPEC_WALL §2.4/§2.4b/§8.3).
//!
//! One transport, several surfaces: the metrics exposition and the health
//! and readiness routes. The rules are the same for every surface — bounded
//! request head, bounded concurrent connections, read deadline, one request
//! per connection — so a surface differs only in what it answers.
#[cfg(test)]
mod tests;

use hbb_common::{
    log, sleep,
    tokio::{
        self,
        io::AsyncReadExt,
        net::{TcpListener, TcpStream},
        sync::Semaphore,
    },
};
use std::{
    future::Future,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::Arc,
};

/// The future a handler returns. The surfaces answer with different code, so
/// the accept loop takes the answer as a boxed future instead of knowing
/// either surface.
pub(crate) type HandlerFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// The request line plus headers are capped at this size; an over-long head
/// closes the connection instead of being answered.
pub(crate) const HEAD_MAX: usize = 2 << 10;
/// At most this many connections are served at a time; the excess is closed
/// at once.
pub(crate) const MAX_CONNECTIONS: usize = 8;
/// A connection that does not send its request in time is closed.
pub(crate) const READ_TIMEOUT_MS: u64 = 10_000;

/// The address a surface binds: the port knob decides whether the surface
/// runs at all, the bind knob decides where. An unset or invalid value keeps
/// its documented default; port `0` disables the surface and wins over the
/// bind address.
pub(crate) async fn bind_addr(
    port_env: &str,
    default_port: usize,
    bind_env: &str,
    surface: &str,
) -> Option<SocketAddr> {
    let port = parse_port(
        port_env,
        crate::common::get_arg_opt(port_env).as_deref(),
        default_port,
    );
    if port == 0 {
        log::info!("{surface} endpoint disabled ({port_env}=0)");
        return None;
    }
    let bind = parse_ip(
        bind_env,
        crate::common::get_arg_opt(bind_env).as_deref(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    Some(SocketAddr::new(bind, port as u16))
}

/// An unset knob keeps the default silently; an invalid or out-of-range value
/// falls back to the documented default with exactly one warn line.
pub(crate) fn parse_port(name: &str, raw: Option<&str>, default: usize) -> usize {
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

pub(crate) fn parse_ip(name: &str, raw: Option<&str>, default: IpAddr) -> IpAddr {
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

/// The accept loop every surface runs on: the connection cap, the one
/// request per connection and the read deadline are the same, only the
/// handler differs.
pub(crate) async fn serve<H>(listener: TcpListener, handler: H)
where
    H: Fn(TcpStream) -> HandlerFuture + Copy + Send + 'static,
{
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        match listener.accept().await {
            Ok((stream, _addr)) => match permits.clone().try_acquire_owned() {
                Ok(permit) => {
                    tokio::spawn(async move {
                        let _permit = permit;
                        handler(stream).await;
                    });
                }
                // Excess connections are closed at once (SPEC_WALL §2.4).
                Err(_) => drop(stream),
            },
            Err(err) => {
                log::warn!("Listener accept failed: {err}");
                sleep(0.1).await;
            }
        }
    }
}

/// Reads the request line plus headers, capped at `HEAD_MAX` bytes.
/// An incomplete head is closed by the caller's read deadline.
pub(crate) async fn read_head(stream: &mut TcpStream) -> Option<Vec<u8>> {
    let mut buf: Vec<u8> = Vec::with_capacity(256);
    let mut chunk = [0u8; 256];
    loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 || buf.len() >= HEAD_MAX {
            return None;
        }
        let room = HEAD_MAX - buf.len();
        buf.extend_from_slice(&chunk[..n.min(room)]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.windows(2).any(|w| w == b"\n\n") {
            return Some(buf);
        }
    }
}

/// One response with a body: the status line, the content type, the length
/// and the close marker, in that order.
pub(crate) fn http_response(status: u16, content_type: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        reason_phrase(status),
        body.len()
    )
    .into_bytes()
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        404 => "Not Found",
        503 => "Service Unavailable",
        _ => "Unknown",
    }
}

/// Every request that is not served: no body, no content type.
pub(crate) fn not_found() -> Vec<u8> {
    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
}
