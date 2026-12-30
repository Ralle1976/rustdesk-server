mod common;

use std::{
    io::{Read, Write},
    net::TcpStream,
    process::{Child, Command},
    time::Duration,
};
use tempfile::TempDir;

const RELAY: &str = "relay.example.invalid:21117";

/// Kills hbbs before the temporary working directory goes away.
struct Server {
    child: Child,
    port: u16,
    _dir: TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The console ports and the relay list are inherited environment settings, so
/// a value from the caller's shell must not leak into the spawned server; a
/// stray TEST_HBBS would likewise point the start-up self-check at a foreign
/// target.
fn isolated_command(program: &str) -> Command {
    let mut command = Command::new(program);
    for name in ["DB_URL", "RELAY_SERVERS", "ALWAYS_USE_RELAY", "TEST_HBBS"] {
        for (key, _) in std::env::vars_os() {
            if key
                .to_str()
                .map(|key| key.to_uppercase().replace('_', "-") == name.replace('_', "-"))
                .unwrap_or(false)
            {
                command.env_remove(key);
            }
        }
    }
    command
}

/// Sends one console command to the loopback console on PORT-1 and returns the
/// reply; the server closes the connection after a single command.
fn console(port: u16, command: &str) -> String {
    let mut stream =
        TcpStream::connect(("127.0.0.1", port - 1)).expect("console port not reachable");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(command.as_bytes()).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply.trim().to_owned()
}

fn start_hbbs() -> Server {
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
            .arg("-r")
            .arg(RELAY)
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
        let mut server = Server {
            child,
            port,
            _dir: dir,
        };
        if wait_until_ready(&mut server) {
            return server;
        }
        last_log = std::fs::read_to_string(&log_path).unwrap_or_default();
    }
    panic!("hbbs did not start within three attempts; last startup log:\n{last_log}");
}

/// Readiness: the console answers `rs` once the listeners are up.
fn wait_until_ready(server: &mut Server) -> bool {
    for _ in 0..40 {
        if let Ok(Some(_)) = server.child.try_wait() {
            return false;
        }
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", server.port - 1)) {
            stream
                .set_read_timeout(Some(Duration::from_millis(500)))
                .unwrap();
            if stream.write_all(b"rs").is_ok() {
                let mut reply = String::new();
                if stream.read_to_string(&mut reply).is_ok() && !reply.trim().is_empty() {
                    return true;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

#[test]
fn console_always_use_relay_keeps_the_configured_relays() {
    let mut server = start_hbbs();
    let port = server.port;
    assert_eq!(
        console(port, "rs"),
        RELAY,
        "the configured relay list must be reported verbatim"
    );

    assert_eq!(
        console(port, "always-use-relay Y"),
        "ALWAYS_USE_RELAY: true"
    );
    // Regression: the toggle used to be broadcast as the relay list, so every
    // client was pointed at a relay named "Y".
    assert_eq!(console(port, "rs"), RELAY);

    assert_eq!(
        console(port, "always-use-relay N"),
        "ALWAYS_USE_RELAY: false"
    );
    assert_eq!(console(port, "rs"), RELAY);
    assert_eq!(console(port, "aur"), "ALWAYS_USE_RELAY: false");

    let rejected = console(port, "aur maybe");
    assert!(
        rejected.contains("usage: always-use-relay <Y|N>"),
        "unexpected reply: {rejected}"
    );
    assert_eq!(console(port, "rs"), RELAY);

    let _ = server.child.kill();
}

/// A token that is no command is answered, so a typo is never read as an empty
/// view; a readiness probe that sends nothing still gets nothing.
#[test]
fn an_unknown_command_is_answered_not_ignored() {
    let mut server = start_hbbs();
    let port = server.port;
    assert_eq!(console(port, "help"), "unknown command: help");
    assert_eq!(console(port, "?"), "unknown command: ?");

    let mut stream = TcpStream::connect(("127.0.0.1", port - 1)).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.is_empty(), "a silent probe got a reply: {reply}");

    let _ = server.child.kill();
}
