use hbb_common::{
    protobuf::Message,
    rendezvous_proto::{
        register_pk_response, rendezvous_message, RegisterPeer, RegisterPk, RendezvousMessage,
    },
    timeout,
    tokio::net::{TcpStream, UdpSocket},
};
use sqlx::{Connection, Executor, SqliteConnection};
use std::{
    net::SocketAddr,
    path::PathBuf,
    process::{Child, Command},
};
use tempfile::TempDir;

const TEST_ID: &str = "testpeer01";
const FAILED_INSERT_TRIGGER: &str = "forced_insert_failure";

/// Kills hbbs before the temporary working directory goes away.
struct Server {
    child: Child,
    addr: SocketAddr,
    db_path: PathBuf,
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

/// hbbs reads DB_URL from the environment, so inherited aliases must not leak
/// the test registration into a database outside the temporary directory.
fn isolated_command(program: &str) -> Command {
    let mut command = Command::new(program);
    for (key, _) in std::env::vars_os() {
        if key
            .to_str()
            .map(|key| key.to_uppercase().replace('_', "-") == "DB-URL")
            .unwrap_or(false)
        {
            command.env_remove(key);
        }
    }
    command
}

mod common;

async fn start_hbbs() -> Server {
    // A port can be taken between the reservation and the child binding it, so
    // a child that dies during startup is retried with a fresh neighborhood.
    let mut last_log = String::new();
    for _ in 0..3 {
        let port = common::reserve_ports();
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("db_v2.sqlite3");
        let log_path = dir.path().join("hbbs.log");
        let child = isolated_command(env!("CARGO_BIN_EXE_hbbs"))
            .arg("-p")
            .arg(port.to_string())
            .env("DB_URL", &db_path)
            .current_dir(dir.path())
            .stdout(std::process::Stdio::from(
                std::fs::File::create(&log_path).unwrap(),
            ))
            .stderr(std::process::Stdio::from(
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&log_path)
                    .unwrap(),
            ))
            .spawn()
            .unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let mut server = Server {
            child,
            addr,
            db_path,
            _dir: dir,
        };
        if wait_until_ready(&mut server).await {
            return server;
        }
        last_log = std::fs::read_to_string(&log_path).unwrap_or_default();
    }
    panic!("hbbs did not start within three attempts; last startup log:\n{last_log}");
}

/// Readiness: the tcp punch-hole listener accepts and the udp service answers
/// a register_peer probe. The tcp gate keeps the probe from reaching a closed
/// udp port: on Windows that answer is an instant connection reset, which
/// would spend the whole poll budget before hbbs is even listening.
async fn wait_until_ready(server: &mut Server) -> bool {
    let probe_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let probe = register_peer_msg("readiness-probe");
    for _ in 0..40 {
        if let Ok(Some(_)) = server.child.try_wait() {
            return false;
        }
        if TcpStream::connect(server.addr).await.is_ok() {
            probe_socket.send_to(&probe, server.addr).await.unwrap();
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
        hbb_common::sleep(0.1).await;
    }
    false
}

async fn open_db(path: &std::path::Path) -> SqliteConnection {
    SqliteConnection::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap()
}

async fn set_insert_trigger(db: &mut SqliteConnection, enabled: bool) {
    let statement = if enabled {
        format!(
            "create trigger {FAILED_INSERT_TRIGGER} before insert on peer \
             begin select raise(abort, 'forced insert failure'); end"
        )
    } else {
        format!("drop trigger {FAILED_INSERT_TRIGGER}")
    };
    db.execute(statement.as_str()).await.unwrap();
}

async fn stored_pk(db: &mut SqliteConnection, id: &str) -> Option<Vec<u8>> {
    sqlx::query_scalar::<_, Vec<u8>>("select pk from peer where id = ?")
        .bind(id)
        .fetch_optional(db)
        .await
        .unwrap()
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
    let server = start_hbbs().await;
    let addr = server.addr;
    let mut db = open_db(&server.db_path).await;
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();

    // An unknown peer is asked to register its key.
    let request_pk = recv_register_peer(&socket, addr, &register_peer_msg(TEST_ID)).await;
    assert!(request_pk, "hbbs did not ask an unknown peer for its key");

    // A RegisterPk with an empty uuid is rejected explicitly, not dropped.
    let result =
        recv_register_pk_result(&socket, addr, &register_pk_msg(TEST_ID, &[], &[9u8; 32])).await;
    assert_eq!(
        result,
        register_pk_response::Result::INVALID_ID_FORMAT,
        "hbbs dropped a register_pk with empty uuid instead of rejecting it"
    );

    // The same holds for an empty key with a nonempty uuid.
    let result =
        recv_register_pk_result(&socket, addr, &register_pk_msg(TEST_ID, &[7u8; 16], &[])).await;
    assert_eq!(
        result,
        register_pk_response::Result::INVALID_ID_FORMAT,
        "hbbs dropped a register_pk with empty pk instead of rejecting it"
    );

    // A storage failure must be reported and must not publish the registration:
    // the cached uuid/pk would otherwise make an identical retry a no-op.
    set_insert_trigger(&mut db, true).await;
    let result = recv_register_pk_result(
        &socket,
        addr,
        &register_pk_msg(TEST_ID, &[7u8; 16], &[9u8; 32]),
    )
    .await;
    assert_eq!(
        result,
        register_pk_response::Result::SERVER_ERROR,
        "hbbs masked a failed database insert with a success reply"
    );
    assert_eq!(
        stored_pk(&mut db, TEST_ID).await,
        None,
        "the failed registration was persisted nevertheless"
    );

    // The identical retry succeeds and is persisted.
    set_insert_trigger(&mut db, false).await;
    let result = recv_register_pk_result(
        &socket,
        addr,
        &register_pk_msg(TEST_ID, &[7u8; 16], &[9u8; 32]),
    )
    .await;
    assert_eq!(
        result,
        register_pk_response::Result::OK,
        "hbbs answered a retry after a storage failure with an error"
    );
    assert_eq!(
        stored_pk(&mut db, TEST_ID).await,
        Some(vec![9u8; 32]),
        "hbbs answered OK for a registration it never persisted"
    );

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
