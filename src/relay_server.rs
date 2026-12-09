use async_speed_limit::Limiter;
use async_trait::async_trait;
use hbb_common::{
    allow_err, bail,
    bytes::{Bytes, BytesMut},
    futures_util::{sink::SinkExt, stream::StreamExt},
    log,
    protobuf::Message as _,
    rendezvous_proto::*,
    sleep,
    tcp::FramedStream,
    timeout,
    tokio::{
        self,
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        sync::{watch, Mutex, RwLock},
        time::{interval, Duration},
    },
    ResultType,
};
use sodiumoxide::crypto::sign;
use std::{
    collections::{HashMap, HashSet},
    io::prelude::*,
    io::Error,
    net::{IpAddr, SocketAddr},
    sync::atomic::{AtomicUsize, Ordering},
    sync::Arc,
};

type Usage = (usize, usize, usize, usize);
/// The address is kept so the console `sessions` view can list an unpaired leg
/// before its counterpart arrives.
type WaitingPeer = (Arc<()>, SocketAddr, Box<dyn StreamTrait>);

/// A paired relay session as the console `sessions` view reports it: both leg
/// addresses and the moment the pair opened. Traffic numbers stay in USAGE,
/// joined on the pairing leg's `ip:port` (`a` — the second leg to arrive,
/// whose request found the parked partner in `b`).
///
/// `cancel` lets the loopback console close the session without a restart. A
/// sender clone stays in `make_pair_`, so `changed()` never reports a closed
/// channel even when a reused pair id replaces the map entry.
#[derive(Clone)]
struct SessionInfo {
    start: std::time::Instant,
    a: SocketAddr,
    b: SocketAddr,
    cancel: watch::Sender<bool>,
}

/// The USAGE map is keyed by `<ip>:<port>` in exactly this format, so every
/// lookup builds its key the same way — a `SocketAddr`'s Display would wrap
/// IPv6 in brackets and break the join for IPv6 and IPv4-mapped legs.
fn usage_id(addr: &SocketAddr) -> String {
    format!("{}:{}", addr.ip(), addr.port())
}

lazy_static::lazy_static! {
    static ref PEERS: Mutex<HashMap<String, WaitingPeer>> = Default::default();
    static ref USAGE: RwLock<HashMap<String, Usage>> = Default::default();
    static ref SESSIONS: RwLock<HashMap<String, SessionInfo>> = Default::default();
    static ref BLACKLIST: RwLock<HashSet<String>> = Default::default();
    static ref BLOCKLIST: RwLock<HashSet<String>> = Default::default();
}

static DOWNGRADE_THRESHOLD_100: AtomicUsize = AtomicUsize::new(66); // 0.66
static DOWNGRADE_START_CHECK: AtomicUsize = AtomicUsize::new(1_800_000); // in ms
static LIMIT_SPEED: AtomicUsize = AtomicUsize::new(32 * 1024 * 1024); // in bit/s
static TOTAL_BANDWIDTH: AtomicUsize = AtomicUsize::new(1024 * 1024 * 1024); // in bit/s
static SINGLE_BANDWIDTH: AtomicUsize = AtomicUsize::new(128 * 1024 * 1024); // in bit/s
// Only the relay request that opens a pair is a framed message of ours; pairing lifts this
// for a leg that stays framed.
const MAX_RELAY_REQUEST_LEN: usize = 128 << 10;
// Fixed at the handshake, so it is sized for the session a websocket leg carries once paired.
const WS_BUFFER_SIZE: usize = 64 << 10;
// tungstenite's defaults, so lifting the bound restores the transport rather than widening it.
const WS_DEFAULT_MAX_MESSAGE_SIZE: usize = 64 << 20;
const WS_DEFAULT_MAX_FRAME_SIZE: usize = 16 << 20;
// Self-pairing must not turn a framed leg into an unbounded allocation channel, so a
// paired leg keeps the message bound its websocket counterpart would have anyway.
const MAX_RELAY_SESSION_LEN: usize = WS_DEFAULT_MAX_MESSAGE_SIZE;
const BLACKLIST_FILE: &str = "blacklist.txt";
const BLOCKLIST_FILE: &str = "blocklist.txt";

/// Websocket listeners always sit two ports above the relay port, so a port
/// near the end of the range has to be rejected instead of wrapping to a
/// privileged one.
fn websocket_port(port: u16) -> ResultType<u16> {
    port.checked_add(2).ok_or_else(|| {
        hbb_common::anyhow::anyhow!("Invalid port: {port} must be at most {}", u16::MAX - 2)
    })
}

#[tokio::main(flavor = "multi_thread")]
pub async fn start_with_bind(
    bind_addr: Option<IpAddr>,
    port: &str,
    key: &str,
) -> ResultType<()> {
    let key = get_server_sk(key)?;
    if let Ok(mut file) = std::fs::File::open(BLACKLIST_FILE) {
        let mut contents = String::new();
        if file.read_to_string(&mut contents).is_ok() {
            for x in contents.split('\n') {
                if let Some(ip) = x.trim().split(' ').next() {
                    BLACKLIST.write().await.insert(ip.to_owned());
                }
            }
        }
    }
    log::info!(
        "#blacklist({}): {}",
        BLACKLIST_FILE,
        BLACKLIST.read().await.len()
    );
    if let Ok(mut file) = std::fs::File::open(BLOCKLIST_FILE) {
        let mut contents = String::new();
        if file.read_to_string(&mut contents).is_ok() {
            for x in contents.split('\n') {
                if let Some(ip) = x.trim().split(' ').next() {
                    BLOCKLIST.write().await.insert(ip.to_owned());
                }
            }
        }
    }
    log::info!(
        "#blocklist({}): {}",
        BLOCKLIST_FILE,
        BLOCKLIST.read().await.len()
    );
    let port: u16 = port.parse()?;
    log::info!("Listening on tcp :{}", port);
    let port2 = websocket_port(port)?;
    log::info!("Listening on websocket :{}", port2);
    let main_task = async move {
        loop {
            log::info!("Start");
            io_loop(
                crate::common::listen_tcp(bind_addr, port).await?,
                crate::common::listen_tcp(bind_addr, port2).await?,
                crate::common::listen_console(bind_addr, port).await?,
                &key,
            )
            .await;
        }
    };
    let listen_signal = crate::common::listen_signal();
    tokio::select!(
        res = main_task => res,
        res = listen_signal => res,
    )
}

fn check_params() {
    let tmp = crate::common::get_arg("DOWNGRADE_THRESHOLD")
        .parse::<f64>()
        .unwrap_or(0.);
    if tmp > 0. {
        DOWNGRADE_THRESHOLD_100.store((tmp * 100.) as _, Ordering::SeqCst);
    }
    log::info!(
        "DOWNGRADE_THRESHOLD: {}",
        DOWNGRADE_THRESHOLD_100.load(Ordering::SeqCst) as f64 / 100.
    );
    let tmp = crate::common::get_arg("DOWNGRADE_START_CHECK")
        .parse::<usize>()
        .unwrap_or(0);
    if tmp > 0 {
        DOWNGRADE_START_CHECK.store(tmp * 1000, Ordering::SeqCst);
    }
    log::info!(
        "DOWNGRADE_START_CHECK: {}s",
        DOWNGRADE_START_CHECK.load(Ordering::SeqCst) / 1000
    );
    let tmp = crate::common::get_arg("LIMIT_SPEED")
        .parse::<f64>()
        .unwrap_or(0.);
    if tmp > 0. {
        LIMIT_SPEED.store((tmp * 1024. * 1024.) as usize, Ordering::SeqCst);
    }
    log::info!(
        "LIMIT_SPEED: {}Mb/s",
        LIMIT_SPEED.load(Ordering::SeqCst) as f64 / 1024. / 1024.
    );
    let tmp = crate::common::get_arg("TOTAL_BANDWIDTH")
        .parse::<f64>()
        .unwrap_or(0.);
    if tmp > 0. {
        TOTAL_BANDWIDTH.store((tmp * 1024. * 1024.) as usize, Ordering::SeqCst);
    }

    log::info!(
        "TOTAL_BANDWIDTH: {}Mb/s",
        TOTAL_BANDWIDTH.load(Ordering::SeqCst) as f64 / 1024. / 1024.
    );
    let tmp = crate::common::get_arg("SINGLE_BANDWIDTH")
        .parse::<f64>()
        .unwrap_or(0.);
    if tmp > 0. {
        SINGLE_BANDWIDTH.store((tmp * 1024. * 1024.) as usize, Ordering::SeqCst);
    }
    log::info!(
        "SINGLE_BANDWIDTH: {}Mb/s",
        SINGLE_BANDWIDTH.load(Ordering::SeqCst) as f64 / 1024. / 1024.
    )
}

async fn check_cmd(cmd: &str, limiter: Limiter) -> String {
    use std::fmt::Write;

    let mut res = "".to_owned();
    let mut fds = cmd.trim().split(' ');
    match fds.next() {
        Some("h") => {
            res = format!(
                "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
                "blacklist-add(ba) <ip>",
                "blacklist-remove(br) <ip>",
                "blacklist(b) <ip>",
                "blocklist-add(Ba) <ip>",
                "blocklist-remove(Br) <ip>",
                "blocklist(B) <ip>",
                "downgrade-threshold(dt) [value]",
                "downgrade-start-check(t) [value(second)]",
                "limit-speed(ls) [value(Mb/s)]",
                "total-bandwidth(tb) [value(Mb/s)]",
                "single-bandwidth(sb) [value(Mb/s)]",
                "usage(u)",
                "sessions(s)",
                "kill(k) <uuid>"
            )
        }
        Some("blacklist-add" | "ba") => {
            if let Some(ip) = fds.next() {
                for ip in ip.split('|') {
                    BLACKLIST.write().await.insert(ip.to_owned());
                }
            }
        }
        Some("blacklist-remove" | "br") => {
            if let Some(ip) = fds.next() {
                if ip == "all" {
                    BLACKLIST.write().await.clear();
                } else {
                    for ip in ip.split('|') {
                        BLACKLIST.write().await.remove(ip);
                    }
                }
            }
        }
        Some("blacklist" | "b") => {
            if let Some(ip) = fds.next() {
                res = format!("{}\n", BLACKLIST.read().await.get(ip).is_some());
            } else {
                for ip in BLACKLIST.read().await.clone().into_iter() {
                    let _ = writeln!(res, "{ip}");
                }
            }
        }
        Some("blocklist-add" | "Ba") => {
            if let Some(ip) = fds.next() {
                for ip in ip.split('|') {
                    BLOCKLIST.write().await.insert(ip.to_owned());
                }
            }
        }
        Some("blocklist-remove" | "Br") => {
            if let Some(ip) = fds.next() {
                if ip == "all" {
                    BLOCKLIST.write().await.clear();
                } else {
                    for ip in ip.split('|') {
                        BLOCKLIST.write().await.remove(ip);
                    }
                }
            }
        }
        Some("blocklist" | "B") => {
            if let Some(ip) = fds.next() {
                res = format!("{}\n", BLOCKLIST.read().await.get(ip).is_some());
            } else {
                for ip in BLOCKLIST.read().await.clone().into_iter() {
                    let _ = writeln!(res, "{ip}");
                }
            }
        }
        Some("downgrade-threshold" | "dt") => {
            if let Some(v) = fds.next() {
                if let Ok(v) = v.parse::<f64>() {
                    if v > 0. {
                        DOWNGRADE_THRESHOLD_100.store((v * 100.) as _, Ordering::SeqCst);
                    }
                }
            } else {
                res = format!(
                    "{}\n",
                    DOWNGRADE_THRESHOLD_100.load(Ordering::SeqCst) as f64 / 100.
                );
            }
        }
        Some("downgrade-start-check" | "t") => {
            if let Some(v) = fds.next() {
                if let Ok(v) = v.parse::<usize>() {
                    if v > 0 {
                        DOWNGRADE_START_CHECK.store(v * 1000, Ordering::SeqCst);
                    }
                }
            } else {
                res = format!("{}s\n", DOWNGRADE_START_CHECK.load(Ordering::SeqCst) / 1000);
            }
        }
        Some("limit-speed" | "ls") => {
            if let Some(v) = fds.next() {
                if let Ok(v) = v.parse::<f64>() {
                    if v > 0. {
                        LIMIT_SPEED.store((v * 1024. * 1024.) as _, Ordering::SeqCst);
                    }
                }
            } else {
                res = format!(
                    "{}Mb/s\n",
                    LIMIT_SPEED.load(Ordering::SeqCst) as f64 / 1024. / 1024.
                );
            }
        }
        Some("total-bandwidth" | "tb") => {
            if let Some(v) = fds.next() {
                if let Ok(v) = v.parse::<f64>() {
                    if v > 0. {
                        TOTAL_BANDWIDTH.store((v * 1024. * 1024.) as _, Ordering::SeqCst);
                        limiter.set_speed_limit(TOTAL_BANDWIDTH.load(Ordering::SeqCst) as _);
                    }
                }
            } else {
                res = format!(
                    "{}Mb/s\n",
                    TOTAL_BANDWIDTH.load(Ordering::SeqCst) as f64 / 1024. / 1024.
                );
            }
        }
        Some("single-bandwidth" | "sb") => {
            if let Some(v) = fds.next() {
                if let Ok(v) = v.parse::<f64>() {
                    if v > 0. {
                        SINGLE_BANDWIDTH.store((v * 1024. * 1024.) as _, Ordering::SeqCst);
                    }
                }
            } else {
                res = format!(
                    "{}Mb/s\n",
                    SINGLE_BANDWIDTH.load(Ordering::SeqCst) as f64 / 1024. / 1024.
                );
            }
        }
        Some("usage" | "u") => {
            let mut tmp: Vec<(String, Usage)> = USAGE
                .read()
                .await
                .iter()
                .map(|x| (x.0.clone(), *x.1))
                .collect();
            tmp.sort_by(|a, b| ((b.1).1).partial_cmp(&(a.1).1).unwrap());
            for (ip, (elapsed, total, highest, speed)) in tmp {
                if elapsed == 0 {
                    continue;
                }
                let _ = writeln!(
                    res,
                    "{}: {}s {:.2}MB {}kb/s {}kb/s {}kb/s",
                    ip,
                    elapsed / 1000,
                    total as f64 / 1024. / 1024. / 8.,
                    highest,
                    total / elapsed,
                    speed
                );
            }
        }
        Some("sessions" | "s") => {
            // Snapshot the maps one at a time: a read guard held across the
            // next lock acquisition would queue the console behind relay-tick
            // writers instead of returning promptly.
            let mut sessions: Vec<(String, SessionInfo)> = SESSIONS
                .read()
                .await
                .iter()
                .map(|(uuid, session)| (uuid.clone(), session.clone()))
                .collect();
            sessions.sort_by(|a, b| a.0.cmp(&b.0));
            let usage = USAGE.read().await.clone();
            for (uuid, session) in sessions {
                match usage.get(&usage_id(&session.a)) {
                    Some((_, total, _, speed)) => {
                        let _ = writeln!(
                            res,
                            "{}: {} <-> {}, {}s {:.2}MB {}kb/s",
                            uuid,
                            session.a,
                            session.b,
                            session.start.elapsed().as_secs(),
                            *total as f64 / 1024. / 1024. / 8.,
                            speed
                        );
                    }
                    None => {
                        let _ = writeln!(
                            res,
                            "{}: {} <-> {}, {}s",
                            uuid,
                            session.a,
                            session.b,
                            session.start.elapsed().as_secs()
                        );
                    }
                }
            }
            let mut waiting: Vec<(String, SocketAddr)> = PEERS
                .lock()
                .await
                .iter()
                .map(|(uuid, (_, addr, _))| (uuid.clone(), *addr))
                .collect();
            waiting.sort_by(|a, b| a.0.cmp(&b.0));
            for (uuid, addr) in waiting {
                let _ = writeln!(res, "{}: waiting from {}", uuid, addr);
            }
        }
        Some("kill" | "k") => {
            if let Some(uuid) = fds.next() {
                res = kill_session(uuid).await;
            }
        }
        _ => {}
    }
    res
}

async fn io_loop(
    listener: TcpListener,
    listener2: TcpListener,
    listener_console: Option<TcpListener>,
    key: &str,
) {
    check_params();
    let limiter = <Limiter>::new(TOTAL_BANDWIDTH.load(Ordering::SeqCst) as _);
    loop {
        tokio::select! {
            res = listener.accept() => {
                match res {
                    Ok((stream, addr))  => {
                        stream.set_nodelay(true).ok();
                        handle_connection(stream, addr, &limiter, key, false).await;
                    }
                    Err(err) => {
                       log::error!("listener.accept failed: {}", err);
                       break;
                    }
                }
            }
            res = listener2.accept() => {
                match res {
                    Ok((stream, addr))  => {
                        stream.set_nodelay(true).ok();
                        handle_connection(stream, addr, &limiter, key, true).await;
                    }
                    Err(err) => {
                       log::error!("listener2.accept failed: {}", err);
                       break;
                    }
                }
            }
            res = crate::common::accept_or_pending(listener_console.as_ref()) => {
                match res {
                    Ok((stream, addr))  => {
                        stream.set_nodelay(true).ok();
                        handle_connection(stream, addr, &limiter, key, false).await;
                    }
                    Err(err) => {
                       log::error!("console listener.accept failed: {}", err);
                       break;
                    }
                }
            }
        }
    }
}

/// Accepts a relay connection and routes loopback console requests separately.
async fn handle_connection(
    stream: TcpStream,
    addr: SocketAddr,
    limiter: &Limiter,
    key: &str,
    ws: bool,
) {
    let ip = hbb_common::try_into_v4(addr).ip();
    if !ws && ip.is_loopback() {
        let limiter = limiter.clone();
        tokio::spawn(async move {
            let mut stream = stream;
            let mut buffer = [0; 1024];
            if let Ok(Ok(n)) = timeout(1000, stream.read(&mut buffer[..])).await {
                if let Ok(data) = std::str::from_utf8(&buffer[..n]) {
                    let res = check_cmd(data, limiter).await;
                    if let Err(err) = timeout(1000, stream.write_all(res.as_bytes()))
                        .await
                        .unwrap_or_else(|elapsed| Err(elapsed.into()))
                    {
                        log::warn!("Failed to send the console reply: {err}");
                    }
                }
            }
        });
        return;
    }
    let ip = ip.to_string();
    let reported = addr.ip().to_string();
    let listed = |list: &HashSet<String>| list.contains(&ip) || list.contains(&reported);
    if listed(&*BLOCKLIST.read().await) {
        log::info!("{} blocked", ip);
        return;
    }
    let key = key.to_owned();
    let limiter = limiter.clone();
    tokio::spawn(async move {
        allow_err!(make_pair(stream, addr, &key, limiter, ws).await);
    });
}

/// Prepares a TCP or WebSocket relay stream and begins pairing.
async fn make_pair(
    stream: TcpStream,
    mut addr: SocketAddr,
    key: &str,
    limiter: Limiter,
    ws: bool,
) -> ResultType<()> {
    if ws {
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
        let callback = |req: &Request, response: Response| {
            let headers = req.headers();
            // X-Real-IP / X-Forwarded-For are trusted as-is so that the real
            // client IP is preserved when the WebSocket port runs behind a
            // reverse proxy (WSS). They are NOT validated: anyone who can reach
            // this port directly can spoof an arbitrary IP, bypassing IP-based
            // rate limiting / blocking and corrupting logged IPs. Do not expose
            // the WebSocket port directly to untrusted networks; only the
            // reverse proxy, which overwrites these headers, should be able to
            // connect to it.
            // https://github.com/rustdesk/rustdesk-server/issues/634
            let real_ip = headers
                .get("X-Real-IP")
                .or_else(|| headers.get("X-Forwarded-For"))
                .and_then(|header_value| header_value.to_str().ok());
            if let Some(ip) = real_ip {
                if let Ok(ip) = ip.parse() {
                    addr = SocketAddr::new(ip, addr.port());
                }
            }
            Ok(response)
        };
        // The message bound is set in make_pair_, once the handshake is done.
        let ws_config = tungstenite::protocol::WebSocketConfig::default()
            .read_buffer_size(WS_BUFFER_SIZE)
            .write_buffer_size(WS_BUFFER_SIZE);
        let ws_stream = timeout(
            30_000,
            tokio_tungstenite::accept_hdr_async_with_config(stream, callback, Some(ws_config)),
        )
        .await??;
        make_pair_(ws_stream, addr, key, limiter).await;
    } else {
        make_pair_(FramedStream::from(stream, addr), addr, key, limiter).await;
    }
    Ok(())
}

/// Checks a configured relay key and pairs a request with a waiting connection.
async fn make_pair_(stream: impl StreamTrait, addr: SocketAddr, key: &str, limiter: Limiter) {
    let mut stream = stream;
    stream.set_max_packet_length(MAX_RELAY_REQUEST_LEN);
    if let Ok(Some(Ok(bytes))) = timeout(30_000, stream.recv()).await {
        if let Ok(msg_in) = RendezvousMessage::parse_from_bytes(&bytes) {
            if let Some(rendezvous_message::Union::RequestRelay(rf)) = msg_in.union {
                if !key.is_empty() && rf.licence_key != key {
                    log::warn!("Relay authentication failed from {} - invalid key", addr);
                    return;
                }
                if !rf.uuid.is_empty() {
                    let mut peers = PEERS.lock().await;
                    if let Some((_, waiting_addr, mut peer)) = peers.remove(&rf.uuid) {
                        drop(peers);
                        log::info!("Relayrequest {} from {} got paired", rf.uuid, addr);
                        let id = usage_id(&addr);
                        let (cancel, mut cancel_rx) = watch::channel(false);
                        USAGE.write().await.insert(id.clone(), Default::default());
                        SESSIONS.write().await.insert(
                            rf.uuid.clone(),
                            SessionInfo {
                                start: std::time::Instant::now(),
                                a: addr,
                                b: waiting_addr,
                                cancel: cancel.clone(),
                            },
                        );
                        if !stream.is_ws() && !peer.is_ws() {
                            peer.set_raw();
                            stream.set_raw();
                            log::info!("Both are raw");
                        } else {
                            // A leg that stays framed now carries session data; the
                            // session bound is what a websocket leg accepts anyway,
                            // so frame headers alone cannot drive allocation beyond it.
                            peer.set_max_packet_length(MAX_RELAY_SESSION_LEN);
                            stream.set_max_packet_length(MAX_RELAY_SESSION_LEN);
                        }
                        if let Err(err) = relay(
                            addr,
                            &mut stream,
                            &mut peer,
                            limiter,
                            id.clone(),
                            &mut cancel_rx,
                        )
                        .await
                        {
                            log::info!("Relay of {} closed: {}", addr, err);
                        } else {
                            log::info!("Relay of {} closed", addr);
                        }
                        // The session is over: it leaves the console `sessions`
                        // view together with its usage numbers. Only a stored
                        // entry that still names these two legs is ours — a
                        // reused client-chosen pair id must not have its
                        // replacement deleted from under it.
                        let mut sessions = SESSIONS.write().await;
                        if sessions
                            .get(&rf.uuid)
                            .is_some_and(|stored| stored.a == addr && stored.b == waiting_addr)
                        {
                            sessions.remove(&rf.uuid);
                        }
                        USAGE.write().await.remove(&id);
                    } else {
                        log::info!("New relay request {} from {}", rf.uuid, addr);
                        let generation = Arc::new(());
                        peers.insert(rf.uuid.clone(), (generation.clone(), addr, Box::new(stream)));
                        drop(peers);
                        sleep(30.).await;
                        expire_waiter(&mut *PEERS.lock().await, &rf.uuid, &generation);
                    }
                }
            }
        }
    }
}

/// Closes the session (or waiting leg) with this pair id from the loopback
/// console. An active session is signalled so its relay loop breaks and runs
/// the usual ownership-checked teardown; a waiting leg is dropped, which closes
/// its socket and lets its 30s expiry find nothing left to remove.
async fn kill_session(uuid: &str) -> String {
    let active = SESSIONS
        .read()
        .await
        .get(uuid)
        .map(|session| session.cancel.send(true).is_ok());
    if active == Some(true) {
        return "true\n".to_owned();
    }
    if active.is_none() && PEERS.lock().await.remove(uuid).is_some() {
        return "true\n".to_owned();
    }
    "false\n".to_owned()
}

/// Removes a waiting connection only if it still owns the requested pair ID.
fn expire_waiter(peers: &mut HashMap<String, WaitingPeer>, id: &str, generation: &Arc<()>) {
    if peers.get(id).map(|(current, _, _)| Arc::ptr_eq(current, generation)).unwrap_or(false) {
        peers.remove(id);
    }
}

/// Forwards traffic in both directions while enforcing relay limits and timeouts.
async fn relay(
    addr: SocketAddr,
    stream: &mut impl StreamTrait,
    peer: &mut Box<dyn StreamTrait>,
    total_limiter: Limiter,
    id: String,
    cancel: &mut watch::Receiver<bool>,
) -> ResultType<()> {
    let ip = addr.ip().to_string();
    // The dual-stack listener reports an IPv4 client as ::ffff:a.b.c.d; lists may hold either form.
    let unmapped = hbb_common::try_into_v4(addr).ip().to_string();
    let listed = |list: &HashSet<String>| list.contains(&ip) || list.contains(&unmapped);
    let mut tm = std::time::Instant::now();
    let mut elapsed = 0;
    let mut total = 0;
    let mut total_s = 0;
    let mut highest_s = 0;
    let mut downgrade: bool = false;
    let mut blacked: bool = false;
    let sb = SINGLE_BANDWIDTH.load(Ordering::SeqCst) as f64;
    let limiter = <Limiter>::new(sb);
    let blacklist_limiter = <Limiter>::new(LIMIT_SPEED.load(Ordering::SeqCst) as _);
    let downgrade_threshold =
        (sb * DOWNGRADE_THRESHOLD_100.load(Ordering::SeqCst) as f64 / 100. / 1000.) as usize; // in bit/ms
    let mut timer = interval(Duration::from_secs(3));
    let mut last_recv_time = std::time::Instant::now();
    loop {
        tokio::select! {
            res = peer.recv() => {
                if let Some(Ok(bytes)) = res {
                    last_recv_time = std::time::Instant::now();
                    let nb = bytes.len() * 8;
                    if blacked || downgrade {
                        blacklist_limiter.consume(nb).await;
                    } else {
                        limiter.consume(nb).await;
                    }
                    total_limiter.consume(nb).await;
                    total += nb;
                    total_s += nb;
                    if !bytes.is_empty() {
                        timeout(30_000, stream.send_raw(bytes.into())).await??;
                    }
                } else {
                    break;
                }
            },
            res = stream.recv() => {
                if let Some(Ok(bytes)) = res {
                    last_recv_time = std::time::Instant::now();
                    let nb = bytes.len() * 8;
                    if blacked || downgrade {
                        blacklist_limiter.consume(nb).await;
                    } else {
                        limiter.consume(nb).await;
                    }
                    total_limiter.consume(nb).await;
                    total += nb;
                    total_s += nb;
                    if !bytes.is_empty() {
                        timeout(30_000, peer.send_raw(bytes.into())).await??;
                    }
                } else {
                    break;
                }
            },
            _ = timer.tick() => {
                if last_recv_time.elapsed().as_secs() > 30 {
                    bail!("Timeout");
                }
            },
            _ = cancel.changed() => {
                if *cancel.borrow() {
                    bail!("Killed from console");
                }
            }
        }

        let n = tm.elapsed().as_millis() as usize;
        if n >= 1_000 {
            if listed(&*BLOCKLIST.read().await) {
                log::info!("{} blocked", ip);
                break;
            }
            blacked = listed(&*BLACKLIST.read().await);
            tm = std::time::Instant::now();
            let speed = total_s / n;
            if speed > highest_s {
                highest_s = speed;
            }
            elapsed += n;
            USAGE.write().await.insert(
                id.clone(),
                (elapsed as _, total as _, highest_s as _, speed as _),
            );
            total_s = 0;
            if elapsed > DOWNGRADE_START_CHECK.load(Ordering::SeqCst)
                && !downgrade
                && total > elapsed * downgrade_threshold
            {
                downgrade = true;
                log::info!(
                    "Downgrade {}, exceed downgrade threshold {}bit/ms in {}ms",
                    id,
                    downgrade_threshold,
                    elapsed
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestStream {
        data: Option<BytesMut>,
        blocked: bool,
    }

    #[async_trait]
    impl StreamTrait for TestStream {
        /// Provides the test stream receive behavior.
        async fn recv(&mut self) -> Option<Result<BytesMut, Error>> {
            match self.data.take() {
                Some(data) => Some(Ok(data)),
                None => std::future::pending().await,
            }
        }
        /// Simulates a relay write for the test stream.
        async fn send_raw(&mut self, _: Bytes) -> ResultType<()> {
            if self.blocked { std::future::pending().await } else { Ok(()) }
        }
        /// Uses non-WebSocket framing for the test stream.
        fn is_ws(&self) -> bool { false }
        /// Leaves the test stream unchanged when raw mode is requested.
        fn set_raw(&mut self) {}
        fn set_max_packet_length(&mut self, _: usize) {}
    }

    /// Checks that a blocked relay write ends with a timeout in the selected direction.
    async fn check_blocked_send(from_peer: bool) {
        let mut stream = TestStream {
            data: if from_peer { None } else { Some(BytesMut::from(&b"x"[..])) },
            blocked: from_peer,
        };
        let mut peer: Box<dyn StreamTrait> = Box::new(TestStream {
            data: if from_peer { Some(BytesMut::from(&b"x"[..])) } else { None },
            blocked: !from_peer,
        });
        let (_cancel_tx, mut cancel_rx) = watch::channel(false);
        let result = timeout(35_000, relay(
            "127.0.0.1:1".parse().unwrap(), &mut stream, &mut peer,
            Limiter::new(1_000_000.), "blocked-send-test".to_owned(),
            &mut cancel_rx,
        )).await.expect("a blocked relay write must finish within its deadline");
        let error = result.expect_err("the blocked write must fail");
        assert!(error.downcast_ref::<tokio::time::error::Elapsed>().is_some());
    }

    /// Checks that stalled writes time out in either relay direction.
    #[tokio::test]
    async fn blocked_writes_in_both_directions_time_out() {
        tokio::join!(check_blocked_send(false), check_blocked_send(true));
    }

    #[tokio::test]
    async fn only_a_blocklisted_ipv4_client_on_the_dual_stack_listener_is_cut_off() {
        // The plain form is what `ba` is usually given; the mapped one is what `usage` shows.
        // A client not listed must outlive the first list check, which runs at 3 s.
        for (entry, client, cut_off) in [
            ("192.0.2.55", "[::ffff:192.0.2.55]:1", true),
            ("::ffff:192.0.2.55", "[::ffff:192.0.2.55]:1", true),
            ("192.0.2.55", "[::ffff:192.0.2.56]:1", false),
        ] {
            BLOCKLIST.write().await.insert(entry.to_owned());
            let mut stream = TestStream {
                data: None,
                blocked: false,
            };
            let mut peer: Box<dyn StreamTrait> = Box::new(TestStream {
                data: None,
                blocked: false,
            });
            let (_cancel_tx, mut cancel_rx) = watch::channel(false);
            let result = timeout(
                if cut_off { 10_000 } else { 4_000 },
                relay(
                    client.parse().unwrap(),
                    &mut stream,
                    &mut peer,
                    Limiter::new(1_000_000.),
                    "blocklist-test".to_owned(),
                    &mut cancel_rx,
                ),
            )
            .await;
            BLOCKLIST.write().await.remove(entry);
            assert!(
                matches!((cut_off, &result), (true, Ok(Ok(()))) | (false, Err(_))),
                "client {client}, blocklist entry {entry}: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_client_blocklisted_in_either_form_is_refused_at_accept() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        for (entry, refused) in [
            ("192.0.2.57", true),
            ("::ffff:192.0.2.57", true),
            ("192.0.2.58", false),
        ] {
            BLOCKLIST.write().await.insert(entry.to_owned());
            let mut client = TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let addr = "[::ffff:192.0.2.57]:1".parse().unwrap();
            handle_connection(stream, addr, &Limiter::new(1_000_000.), "", false).await;
            BLOCKLIST.write().await.remove(entry);
            let read = timeout(1_000, client.read(&mut [0; 1])).await;
            assert!(
                matches!((refused, &read), (true, Ok(Ok(0))) | (false, Err(_))),
                "blocklist entry {entry}: {read:?}"
            );
        }
    }

    #[tokio::test]
    async fn help_lists_the_sessions_command() {
        assert!(check_cmd("h", Limiter::new(1.)).await.contains("sessions(s)"));
    }

    #[tokio::test]
    async fn sessions_command_lists_active_and_waiting_legs() {
        let a: SocketAddr = "192.0.2.10:21116".parse().unwrap();
        let b: SocketAddr = "192.0.2.11:21117".parse().unwrap();
        let waiting_addr: SocketAddr = "192.0.2.12:21118".parse().unwrap();

        SESSIONS.write().await.insert(
            "active-uuid".to_owned(),
            SessionInfo {
                start: std::time::Instant::now(),
                a,
                b,
                cancel: watch::channel(false).0,
            },
        );
        USAGE.write()
            .await
            .insert(usage_id(&a), (1_500, 80_000_000, 12_000, 9_000));
        PEERS.lock().await.insert(
            "waiting-uuid".to_owned(),
            (
                Arc::new(()),
                waiting_addr,
                Box::new(TestStream {
                    data: None,
                    blocked: false,
                }) as Box<dyn StreamTrait>,
            ),
        );
        SESSIONS.write().await.insert(
            "bare-uuid".to_owned(),
            SessionInfo {
                start: std::time::Instant::now(),
                a: "192.0.2.13:1".parse().unwrap(),
                b: "192.0.2.14:1".parse().unwrap(),
                cancel: watch::channel(false).0,
            },
        );

        let out = check_cmd("sessions", Limiter::new(1.)).await;
        assert!(
            out.contains(&format!("active-uuid: {a} <-> {b}, 0s 9.54MB 9000kb/s")),
            "active session line wrong: {out}"
        );
        assert!(
            out.contains("bare-uuid: 192.0.2.13:1 <-> 192.0.2.14:1, 0s\n"),
            "session without usage numbers must print without traffic: {out}"
        );
        assert!(
            out.contains(&format!("waiting-uuid: waiting from {waiting_addr}\n")),
            "waiting leg line wrong: {out}"
        );
        let active_at = out.find("active-uuid").expect("active session missing");
        let bare_at = out.find("bare-uuid").expect("bare session missing");
        let waiting_at = out.find("waiting-uuid").expect("waiting leg missing");
        assert!(active_at < bare_at && bare_at < waiting_at, "ordering wrong: {out}");

        SESSIONS.write().await.remove("active-uuid");
        USAGE.write().await.remove(&usage_id(&a));
        SESSIONS.write().await.remove("bare-uuid");
        PEERS.lock().await.remove("waiting-uuid");
        let after = check_cmd("sessions", Limiter::new(1.)).await;
        assert!(
            !after.contains("active-uuid")
                && !after.contains("bare-uuid")
                && !after.contains("waiting-uuid"),
            "own entries not cleaned up: {after}"
        );
    }

    #[tokio::test]
    async fn sessions_command_joins_ipv6_usage_numbers() {
        let a: SocketAddr = "[2001:db8::10]:21116".parse().unwrap();
        let b: SocketAddr = "[2001:db8::11]:21117".parse().unwrap();

        SESSIONS.write().await.insert(
            "ipv6-uuid".to_owned(),
            SessionInfo {
                start: std::time::Instant::now(),
                a,
                b,
                cancel: watch::channel(false).0,
            },
        );
        USAGE.write()
            .await
            .insert(usage_id(&a), (1_500, 80_000_000, 12_000, 9_000));

        let out = check_cmd("sessions", Limiter::new(1.)).await;
        assert!(
            out.contains(&format!("ipv6-uuid: {a} <-> {b}, 0s 9.54MB 9000kb/s")),
            "an IPv6 session must join its usage numbers: {out}"
        );

        SESSIONS.write().await.remove("ipv6-uuid");
        USAGE.write().await.remove(&usage_id(&a));
        let after = check_cmd("sessions", Limiter::new(1.)).await;
        assert!(
            !after.contains("ipv6-uuid"),
            "own entry not cleaned up: {after}"
        );
    }

    #[tokio::test]
    async fn help_lists_the_kill_command() {
        assert!(check_cmd("h", Limiter::new(1.))
            .await
            .contains("kill(k) <uuid>"));
    }

    #[tokio::test]
    async fn kill_command_closes_active_session_and_waiting_leg() {
        let a: SocketAddr = "192.0.2.21:21116".parse().unwrap();
        let b: SocketAddr = "192.0.2.22:21117".parse().unwrap();
        let (cancel, cancel_rx) = watch::channel(false);
        SESSIONS.write().await.insert(
            "kill-active".to_owned(),
            SessionInfo {
                start: std::time::Instant::now(),
                a,
                b,
                cancel,
            },
        );

        assert_eq!(
            check_cmd("kill kill-active", Limiter::new(1.)).await,
            "true\n"
        );
        assert!(
            cancel_rx.has_changed().unwrap_or(false),
            "the relay loop was not signalled"
        );
        // The relay loop removes its entry after the signal; the test clears the
        // one it injected itself.
        SESSIONS.write().await.remove("kill-active");

        PEERS.lock().await.insert(
            "kill-waiting".to_owned(),
            (
                Arc::new(()),
                "192.0.2.23:21118".parse().unwrap(),
                Box::new(TestStream {
                    data: None,
                    blocked: false,
                }) as Box<dyn StreamTrait>,
            ),
        );
        assert_eq!(check_cmd("k kill-waiting", Limiter::new(1.)).await, "true\n");
        assert!(
            PEERS.lock().await.get("kill-waiting").is_none(),
            "waiting leg survived the kill"
        );

        assert_eq!(
            check_cmd("kill kill-unknown", Limiter::new(1.)).await,
            "false\n"
        );
    }
}

/// Returns the configured relay key or resolves a signing key to its public value.
fn get_server_sk(key: &str) -> ResultType<String> {
    let mut key = key.to_owned();
    if let Ok(sk) = base64::decode(&key) {
        if sk.len() == sign::SECRETKEYBYTES {
            log::info!("The key is a crypto private key");
            key = base64::encode(&sk[(sign::SECRETKEYBYTES / 2)..]);
        }
    }

    if key == "-" || key == "_" {
        let (pk, _) = crate::common::gen_sk(300)?;
        key = pk;
    }

    if !key.is_empty() {
        log::info!("Key: {}", key);
    }

    Ok(key)
}

#[async_trait]
trait StreamTrait: Send + Sync + 'static {
    async fn recv(&mut self) -> Option<Result<BytesMut, Error>>;
    async fn send_raw(&mut self, bytes: Bytes) -> ResultType<()>;
    fn is_ws(&self) -> bool;
    fn set_raw(&mut self);
    fn set_max_packet_length(&mut self, n: usize);
}

#[async_trait]
impl StreamTrait for FramedStream {
    async fn recv(&mut self) -> Option<Result<BytesMut, Error>> {
        self.next().await
    }

    async fn send_raw(&mut self, bytes: Bytes) -> ResultType<()> {
        self.send_bytes(bytes).await
    }

    fn is_ws(&self) -> bool {
        false
    }

    fn set_raw(&mut self) {
        self.set_raw();
    }

    fn set_max_packet_length(&mut self, n: usize) {
        self.codec_mut().set_max_packet_length(n);
    }
}

#[async_trait]
impl StreamTrait for tokio_tungstenite::WebSocketStream<TcpStream> {
    async fn recv(&mut self) -> Option<Result<BytesMut, Error>> {
        if let Some(msg) = self.next().await {
            match msg {
                Ok(msg) => {
                    match msg {
                        tungstenite::Message::Binary(bytes) => {
                            Some(Ok(bytes[..].into())) // to-do: poor performance
                        }
                        _ => Some(Ok(BytesMut::new())),
                    }
                }
                Err(err) => Some(Err(Error::new(std::io::ErrorKind::Other, err.to_string()))),
            }
        } else {
            None
        }
    }

    async fn send_raw(&mut self, bytes: Bytes) -> ResultType<()> {
        Ok(self.send(tungstenite::Message::Binary(bytes)).await?)
    }

    fn is_ws(&self) -> bool {
        true
    }

    fn set_raw(&mut self) {}

    fn set_max_packet_length(&mut self, n: usize) {
        self.set_config(|c| {
            c.max_message_size = Some(n.min(WS_DEFAULT_MAX_MESSAGE_SIZE));
            c.max_frame_size = Some(n.min(WS_DEFAULT_MAX_FRAME_SIZE));
        });
    }
}

#[cfg(test)]
mod message_size_tests {
    use super::*;
    use hbb_common::{bytes_codec::BytesCodec, tokio_util::codec::Encoder};

    async fn serve_one(ws: bool) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, addr) = listener.accept().await.unwrap();
            allow_err!(make_pair(stream, addr, "", <Limiter>::new(f64::INFINITY), ws).await);
        });
        addr
    }

    fn relay_request(uuid: &str) -> Vec<u8> {
        let mut msg = RendezvousMessage::new();
        msg.set_request_relay(RequestRelay {
            uuid: uuid.to_owned(),
            ..Default::default()
        });
        msg.write_to_bytes().unwrap()
    }

    #[hbb_common::tokio::test]
    async fn relay_request_over_the_bound_is_refused_on_its_header() {
        let addr = serve_one(false).await;
        let mut client = TcpStream::connect(addr).await.unwrap();
        let payload_len = MAX_RELAY_REQUEST_LEN + 1;
        let mut frame = BytesMut::new();
        BytesCodec::new()
            .encode(Bytes::from(vec![0u8; payload_len]), &mut frame)
            .unwrap();
        client.write_all(&frame[..frame.len() - payload_len]).await.unwrap();
        let mut byte = [0u8; 1];
        let read = timeout(5_000, client.read(&mut byte))
            .await
            .expect("hbbr waited for the payload of an oversized relay request");
        assert_eq!(read.unwrap(), 0);
    }

    async fn ws_client(addr: SocketAddr) -> tokio_tungstenite::WebSocketStream<TcpStream> {
        let stream = TcpStream::connect(addr).await.unwrap();
        tokio_tungstenite::client_async(format!("ws://{addr}"), stream)
            .await
            .unwrap()
            .0
    }

    #[hbb_common::tokio::test]
    async fn ws_relay_request_over_the_bound_is_refused_on_its_header() {
        let addr = serve_one(true).await;
        let mut ws = ws_client(addr).await;
        let client = ws.get_mut();
        let mut header = vec![0x82, 0xff];
        header.extend_from_slice(&(MAX_RELAY_REQUEST_LEN as u64 + 1).to_be_bytes());
        header.extend_from_slice(&[1, 2, 3, 4]);
        client.write_all(&header).await.unwrap();
        let mut buf = [0u8; 256];
        let closed = timeout(5_000, async {
            while client.read(&mut buf).await.unwrap_or(0) > 0 {}
        })
        .await;
        assert!(closed.is_ok(), "hbbr waited for the payload of an oversized relay request");
    }

    #[hbb_common::tokio::test]
    async fn paired_legs_carry_frames_past_the_relay_request_bound() {
        let uuid = "paired-legs";
        let ws_addr = serve_one(true).await;
        let tcp_addr = serve_one(false).await;
        let mut ws = ws_client(ws_addr).await;
        ws.send(tungstenite::Message::Binary(relay_request(uuid).into()))
            .await
            .unwrap();
        // Park the websocket leg first, so the tcp leg is the one that pairs.
        timeout(5_000, async {
            while !PEERS.lock().await.contains_key(uuid) {
                sleep(0.01).await;
            }
        })
        .await
        .expect("websocket leg never parked");
        let mut tcp = FramedStream::from(TcpStream::connect(tcp_addr).await.unwrap(), tcp_addr);
        tcp.send_bytes(relay_request(uuid).into()).await.unwrap();
        let big = vec![7u8; MAX_RELAY_REQUEST_LEN * 2];
        tcp.send_bytes(big.clone().into()).await.unwrap();
        let got = timeout(5_000, ws.next())
            .await
            .expect("relay did not forward the tcp frame")
            .expect("relay closed the websocket leg")
            .unwrap();
        assert_eq!(got.into_data(), big);
        ws.send(tungstenite::Message::Binary(big.clone().into()))
            .await
            .unwrap();
        let got = tcp
            .next_timeout(5_000)
            .await
            .expect("relay did not forward the websocket message")
            .unwrap();
        assert_eq!(&got[..], &big[..]);
    }
}

#[cfg(test)]
mod waiter_tests {
    use super::*;

    struct TestStream;

    #[async_trait]
    impl StreamTrait for TestStream {
        /// Provides the test stream receive behavior.
        async fn recv(&mut self) -> Option<Result<BytesMut, Error>> { None }
        /// Simulates a relay write for the test stream.
        async fn send_raw(&mut self, _: Bytes) -> ResultType<()> { Ok(()) }
        /// Uses non-WebSocket framing for the test stream.
        fn is_ws(&self) -> bool { false }
        /// Leaves the test stream unchanged when raw mode is requested.
        fn set_raw(&mut self) {}
        fn set_max_packet_length(&mut self, _: usize) {}
    }

    /// Checks that an old timeout cannot remove a replacement waiter.
    #[test]
    fn old_waiter_cannot_expire_a_reused_pair_id() {
        let old = Arc::new(());
        let current = Arc::new(());
        let mut peers: HashMap<String, WaitingPeer> = HashMap::new();
        peers.insert(
            "pair".to_owned(),
            (
                current.clone(),
                "192.0.2.1:21117".parse().unwrap(),
                Box::new(TestStream),
            ),
        );
        expire_waiter(&mut peers, "pair", &old);
        assert!(peers.contains_key("pair"));
        expire_waiter(&mut peers, "pair", &current);
        assert!(!peers.contains_key("pair"));
    }

    /// Checks that the websocket port never wraps into the privileged range.
    #[test]
    fn websocket_port_rejects_ports_that_cannot_hold_port_plus_two() {
        assert_eq!(websocket_port(21117).unwrap(), 21119);
        assert_eq!(websocket_port(u16::MAX - 2).unwrap(), u16::MAX);
        assert!(websocket_port(u16::MAX - 1).is_err());
        assert!(websocket_port(u16::MAX).is_err());
    }
}
