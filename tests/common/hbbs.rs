//! Shared harness for the real-binary hbbs tests: a spawned `hbbs` on a
//! reserved port neighborhood, its readiness and its startup log.
#![allow(dead_code)]

use crate::{common, protocol};
use hbb_common::rendezvous_proto::{rendezvous_message, RendezvousMessage, TestNatRequest};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};
use tempfile::TempDir;

/// Kills hbbs before the temporary working directory goes away.
pub struct Server {
    child: Child,
    pub port: u16,
    log_path: PathBuf,
    _dir: Option<TempDir>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // A failing test keeps the server's own view of what happened.
        if std::thread::panicking() {
            let log = std::fs::read_to_string(&self.log_path).unwrap_or_default();
            eprintln!("hbbs log:\n{log}");
        }
    }
}

impl Server {
    pub fn addr(&self) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.port)
    }
}

pub fn runtime() -> hbb_common::tokio::runtime::Runtime {
    hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Starts `program` without the inherited aliases of the knobs under test, so
/// neither a shell nor a developer's `.env` steers the test server.
fn isolated_command(program: &str) -> Command {
    let mut command = Command::new(program);
    for (key, _) in std::env::vars_os() {
        let knob = key.to_str().is_some_and(|key| {
                matches!(
                    key.to_uppercase().replace('_', "-").as_str(),
                    "DB-URL"
                        | "HBBS-METRICS-PORT"
                        | "HBBS-METRICS-BIND"
                        | "HBBS-HEALTH-PORT"
                        | "HBBS-HEALTH-BIND"
                        | "TEST-HBBS"
                        | "ALWAYS-USE-RELAY"
                )
        });
        if knob {
            command.env_remove(key);
        }
    }
    command
}

/// A port can be taken between the reservation and the child binding it, so
/// a child that dies during startup is retried with a fresh neighborhood.
/// The server only counts as started once it answered the readiness ping.
pub async fn start_hbbs(envs: &[(&str, &str)], key: Option<&str>) -> Server {
    let mut last_log = String::new();
    for _ in 0..3 {
        let dir = TempDir::new().unwrap();
        let mut server = spawn_hbbs(dir.path(), envs, key).await;
        if wait_until_ready(&mut server).await {
            server._dir = Some(dir);
            return server;
        }
        last_log = std::fs::read_to_string(&server.log_path).unwrap_or_default();
    }
    panic!("hbbs did not start within three attempts; last startup log:\n{last_log}");
}

/// Starts hbbs in `dir`, which holds its database and its log, so a test can
/// restart a server on the state its predecessor left behind.
pub async fn start_hbbs_in(dir: &Path, envs: &[(&str, &str)], key: Option<&str>) -> Server {
    let mut last_log = String::new();
    for _ in 0..3 {
        let mut server = spawn_hbbs(dir, envs, key).await;
        if wait_until_ready(&mut server).await {
            return server;
        }
        last_log = std::fs::read_to_string(&server.log_path).unwrap_or_default();
    }
    panic!("hbbs did not start within three attempts; last startup log:\n{last_log}");
}

async fn spawn_hbbs(dir: &Path, envs: &[(&str, &str)], key: Option<&str>) -> Server {
    let port = common::reserve_ports();
    let db_path = dir.join("db_v2.sqlite3");
    let log_path = dir.join("hbbs.log");
    let mut command = isolated_command(env!("CARGO_BIN_EXE_hbbs"));
    command
        .arg("-p")
        .arg(port.to_string())
        .env("DB_URL", &db_path)
        // No test run should post to the external RustDesk update API; a test
        // that needs the check can pass DISABLE_UPDATE_CHECK in `envs`.
        .env("DISABLE_UPDATE_CHECK", "1");
    if let Some(key) = key {
        command.arg("-k").arg(key);
    }
    for (name, value) in envs {
        command.env(name, value);
    }
    let child = command
        .current_dir(dir)
        .stdout(Stdio::from(std::fs::File::create(&log_path).unwrap()))
        .stderr(Stdio::from(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&log_path)
                .unwrap(),
        ))
        .spawn()
        .unwrap();
    Server {
        child,
        port,
        log_path,
        _dir: None,
    }
}

/// Readiness: the NAT listener answers a `TestNatRequest`. No rendezvous
/// counter observes that exchange, so a server past this probe has counted
/// nothing. The NAT listener only answers once hbbs serves its sockets, and
/// the udp socket is bound before any of the listeners.
async fn wait_until_ready(server: &mut Server) -> bool {
    let nat = SocketAddr::new(common::non_loopback_ipv4(), server.port - 1);
    let mut ping = RendezvousMessage::new();
    ping.set_test_nat_request(TestNatRequest::default());
    for _ in 0..40 {
        if let Ok(Some(_)) = server.child.try_wait() {
            return false;
        }
        if let Some(reply) = protocol::try_tcp_roundtrip(nat, &ping, 1_000).await {
            if matches!(
                reply.union,
                Some(rendezvous_message::Union::TestNatResponse(_))
            ) {
                return true;
            }
        }
        hbb_common::sleep(0.1).await;
    }
    false
}

pub async fn wait_for_log(server: &Server, needle: &str) -> String {
    for _ in 0..50 {
        let log = std::fs::read_to_string(&server.log_path).unwrap_or_default();
        if log.contains(needle) {
            return log;
        }
        hbb_common::sleep(0.1).await;
    }
    panic!("`{needle}` missing from the hbbs log within 5s");
}
