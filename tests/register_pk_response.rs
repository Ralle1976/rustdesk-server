use hbb_common::{
    protobuf::Message,
    rendezvous_proto::{
        register_pk_response, rendezvous_message, RegisterPeer, RegisterPk, RendezvousMessage,
    },
    tokio::net::UdpSocket,
    timeout,
};
use sqlx::{sqlite::SqliteConnectOptions, Connection, SqliteConnection};
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Child, Command};
use std::str::FromStr;
use tempfile::TempDir;

const TEST_ID: &str = "testpeer01";

/// Kills hbbs before the temporary working directory goes away.
struct Server {
    child: Child,
    addr: SocketAddr,
    _dir: TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn register_peer_msg(id: &str) -> Vec<u8> {
    let mut msg = RendezvousMessage::new();
    msg.set_register_peer(RegisterPeer {
        id: id.to_owned(),
        ..Default::default()
    });
    msg.write_to_bytes().unwrap()
}

fn register_pk_msg(id: &str, uuid: &[u8], pk: &[u8]) -> Vec<u8> {
    let mut msg = RendezvousMessage::new();
    msg.set_register_pk(RegisterPk {
        id: id.to_owned(),
        uuid: uuid.to_vec().into(),
        pk: pk.to_vec().into(),
        ..Default::default()
    });
    msg.write_to_bytes().unwrap()
}

async fn recv_register_peer(socket: &UdpSocket, addr: SocketAddr, msg: &[u8]) -> bool {
    socket.send_to(msg, addr).await.unwrap();
    for _ in 0..5 {
        let mut buf = [0u8; 4096];
        let (n, _) = timeout(2_000, socket.recv_from(&mut buf))
            .await
            .expect("hbbs did not answer register_peer within 2s")
            .expect("udp recv failed");
        if let Ok(parsed) = RendezvousMessage::parse_from_bytes(&buf[..n]) {
            if let Some(rendezvous_message::Union::RegisterPeerResponse(r)) = parsed.union {
                return r.request_pk;
            }
            // Ignore unrelated datagrams such as configure_update replies.
        }
    }
    panic!("hbbs never answered register_peer");
}

async fn recv_register_pk_result(
    socket: &UdpSocket,
    addr: SocketAddr,
    msg: &[u8],
) -> register_pk_response::Result {
    socket.send_to(msg, addr).await.unwrap();
    for _ in 0..5 {
        let mut buf = [0u8; 4096];
        let (n, _) = timeout(2_000, socket.recv_from(&mut buf))
            .await
            .expect("hbbs did not answer register_pk within 2s")
            .expect("udp recv failed");
        if let Ok(parsed) = RendezvousMessage::parse_from_bytes(&buf[..n]) {
            if let Some(rendezvous_message::Union::RegisterPkResponse(r)) = parsed.union {
                return r
                    .result
                    .enum_value()
                    .expect("hbbs replied with an unknown register_pk result");
            }
            // Ignore unrelated datagrams such as configure_update replies.
        }
    }
    panic!("hbbs never answered register_pk");
}

/// The spawned hbbs also listens on neighbouring ports (-1, +1, +2) and serves udp
/// on the main port, so a whole free neighborhood is reserved instead of a single
/// port. hbbs binds the any-address, so a port that is only free on loopback can
/// still be refused when the child starts.
fn reserve_ports() -> u16 {
    for _ in 0..100 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let neighborhood = [port - 1, port, port + 1, port + 2];
        let tcp_free = neighborhood.iter().all(|p| {
            std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok()
                && std::net::TcpListener::bind(("::", *p)).is_ok()
        });
        // A tcp-only check can pick a port whose udp side is already taken, and hbbs
        // then fails to create its udp listener.
        let udp_free = std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok()
            && std::net::UdpSocket::bind(("::", port)).is_ok();
        if tcp_free && udp_free {
            return port;
        }
    }
    panic!("no free port neighborhood found");
}

/// What the spawned hbbs finds as its database.
#[derive(Clone, Copy)]
enum DbSetup {
    /// An empty database inside the temporary directory.
    Empty,
    /// A database whose peer table refuses every insert, so `update_pk` fails.
    RefuseInserts,
}

/// Prepares the database before the child starts. hbbs only creates the default
/// file and never replaces an existing peer table, so a table that is missing a
/// column hbbs never writes makes every `insert_peer` fail.
async fn prepare_db(path: &Path, setup: DbSetup) {
    if matches!(setup, DbSetup::Empty) {
        return;
    }
    std::fs::File::create(path).unwrap();
    let options = SqliteConnectOptions::from_str(path.to_str().unwrap()).unwrap();
    let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
    sqlx::query(
        "create table peer (
            guid blob primary key not null,
            id varchar(100) not null,
            uuid blob not null,
            pk blob not null,
            created_at datetime not null default(current_timestamp),
            user blob,
            status tinyint,
            note varchar(300),
            info text not null,
            unwritten text not null
        ) without rowid",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    // hbbs opens the same file right after this, so the handle must be gone.
    conn.close().await.unwrap();
}

async fn start_hbbs(setup: DbSetup) -> Server {
    // A neighborhood that was free during the check can still be taken before the
    // child binds it, so a failed start is retried on a fresh one.
    for _ in 0..3 {
        let port = reserve_ports();

        let dir = TempDir::new().unwrap();
        let db = dir.path().join("db_v2.sqlite3");
        prepare_db(&db, setup).await;
        let child = Command::new(env!("CARGO_BIN_EXE_hbbs"))
            .arg("-p")
            .arg(port.to_string())
            .current_dir(dir.path())
            // An inherited DB_URL points the child at a database outside dir, and an
            // absolute path is not isolated by current_dir.
            .env_remove("DB-URL")
            .env_remove("db-url")
            .env_remove("db_url")
            .env("DB_URL", &db)
            .spawn()
            .unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let mut server = Server { child, addr, _dir: dir };
        if server.wait_until_ready().await {
            return server;
        }
    }
    panic!("hbbs did not become ready on any of 3 attempts");
}

impl Server {
    /// Readiness: hbbs answers a register_peer probe once the udp service is up.
    async fn wait_until_ready(&mut self) -> bool {
        let probe_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let probe = register_peer_msg("readiness-probe");
        for _ in 0..40 {
            if let Ok(Some(status)) = self.child.try_wait() {
                eprintln!("hbbs exited during startup with {status}");
                return false;
            }
            probe_socket.send_to(&probe, self.addr).await.unwrap();
            let mut buf = [0u8; 1024];
            if let Ok(Ok((n, _))) = timeout(500, probe_socket.recv_from(&mut buf)).await {
                if let Ok(parsed) = RendezvousMessage::parse_from_bytes(&buf[..n]) {
                    if matches!(
                        parsed.union,
                        Some(rendezvous_message::Union::RegisterPeerResponse(_))
                    ) {
                        return true;
                    }
                }
            }
        }
        false
    }
}

/// rustdesk/rustdesk-server#733: every RegisterPk must get an explicit
/// RegisterPkResponse instead of being dropped silently, and storage failures
/// must not be masked with a success reply.
#[test]
fn register_pk_requests_are_answered_explicitly() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let server = start_hbbs(DbSetup::Empty).await;
    let addr = server.addr;
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();

    // An unknown peer is asked to register its key.
    let request_pk = recv_register_peer(&socket, addr, &register_peer_msg(TEST_ID)).await;
    assert!(request_pk, "hbbs did not ask an unknown peer for its key");

    // A RegisterPk with empty uuid/pk is rejected explicitly, not dropped.
    let result = recv_register_pk_result(&socket, addr, &register_pk_msg(TEST_ID, &[], &[9u8; 32]))
        .await;
    assert_eq!(
        result,
        register_pk_response::Result::INVALID_ID_FORMAT,
        "hbbs dropped a register_pk with empty uuid/pk instead of rejecting it"
    );

    // A uuid without a pk is malformed the same way.
    let result = recv_register_pk_result(&socket, addr, &register_pk_msg(TEST_ID, &[7u8; 16], &[]))
        .await;
    assert_eq!(
        result,
        register_pk_response::Result::INVALID_ID_FORMAT,
        "hbbs accepted a register_pk without a public key"
    );

    // A well-formed registration succeeds.
    let result = recv_register_pk_result(
        &socket,
        addr,
        &register_pk_msg(TEST_ID, &[7u8; 16], &[9u8; 32]),
    )
    .await;
    assert_eq!(result, register_pk_response::Result::OK);

    // So hbbs stops asking for the key.
    let request_pk = recv_register_peer(&socket, addr, &register_peer_msg(TEST_ID)).await;
    assert!(
        !request_pk,
        "hbbs still asks for the key after a successful registration"
    );

    // A second device claiming the same id with a different uuid is refused.
    let result = recv_register_pk_result(
        &socket,
        addr,
        &register_pk_msg(TEST_ID, &[8u8; 16], &[9u8; 32]),
    )
    .await;
    assert_eq!(result, register_pk_response::Result::UUID_MISMATCH);
}

/// rustdesk/rustdesk-server#733: a storage failure must surface as SERVER_ERROR,
/// and the identical retry must reach the storage again instead of being answered
/// with OK from the in-memory peer.
#[test]
fn failed_registration_is_reported_and_stays_retryable() {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run_failed_registration());
}

async fn run_failed_registration() {
    let server = start_hbbs(DbSetup::RefuseInserts).await;
    let addr = server.addr;
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();

    let request_pk = recv_register_peer(&socket, addr, &register_peer_msg(TEST_ID)).await;
    assert!(request_pk, "hbbs did not ask an unknown peer for its key");

    let msg = register_pk_msg(TEST_ID, &[7u8; 16], &[9u8; 32]);
    let result = recv_register_pk_result(&socket, addr, &msg).await;
    assert_eq!(
        result,
        register_pk_response::Result::SERVER_ERROR,
        "hbbs masked a failed storage write with a success reply"
    );

    // The identical retry must not be answered from the cached peer.
    let result = recv_register_pk_result(&socket, addr, &msg).await;
    assert_eq!(
        result,
        register_pk_response::Result::SERVER_ERROR,
        "hbbs answered a retried registration from the cache after a failed write"
    );

    // Nothing was published as registered, so hbbs still asks for the key.
    let request_pk = recv_register_peer(&socket, addr, &register_peer_msg(TEST_ID)).await;
    assert!(
        request_pk,
        "hbbs treated a failed registration as stored"
    );
}
