use std::io::Read;
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};
use tempfile::TempDir;

mod common;

/// Kills hbbr before the temporary working directory goes away.
struct Relay {
    child: Child,
    addr: SocketAddr,
    ws_addr: SocketAddr,
    _dir: TempDir,
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Spawns hbbr in an empty working directory with the given arguments and an
/// optional PORT environment value, returning the child and its stderr when
/// piped.
fn spawn_hbbr(args: &[String], env_port: Option<&str>, pipe_stderr: bool) -> (Child, TempDir) {
    let dir = TempDir::new().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hbbr"));
    cmd.args(args).current_dir(dir.path());
    if let Some(port) = env_port {
        cmd.env("PORT", port);
    }
    if pipe_stderr {
        cmd.stderr(Stdio::piped());
    }
    (cmd.spawn().unwrap(), dir)
}

/// Starts hbbr with the given extra arguments on a reserved neighborhood (`-p`
/// is appended, so the CLI port wins over any PORT environment value) and
/// waits until both listeners (the relay on the reserved port and the
/// websocket on port + 2) accept connections, so the test only passes when
/// that configuration was really bound.
fn start_relay(args: &[&str], env_port: &str) -> Relay {
    let port = common::reserve_ports();
    let mut args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    args.push("-p".to_owned());
    args.push(port.to_string());
    let (child, dir) = spawn_hbbr(&args, Some(env_port), false);
    let mut relay = Relay {
        child,
        addr: SocketAddr::from(([127, 0, 0, 1], port)),
        ws_addr: SocketAddr::from(([127, 0, 0, 1], port + 2)),
        _dir: dir,
    };
    for _ in 0..50 {
        if tcp_accepts(relay.addr) && tcp_accepts(relay.ws_addr) {
            return relay;
        }
        if let Ok(Some(status)) = relay.child.try_wait() {
            panic!("hbbr exited during startup with {status}");
        }
        sleep(Duration::from_millis(200));
    }
    panic!("hbbr did not start listening within 10s");
}

fn tcp_accepts(addr: SocketAddr) -> bool {
    TcpStream::connect(addr).is_ok()
}

/// The PORT env value is shifted by +1 even when a CLI -p overrides the
/// result, so an unguarded shift overflowed the debug build before the CLI
/// override could take effect. An env value that cannot hold PORT + 1 must
/// fall back silently instead of aborting the start-up.
#[test]
fn overflowing_env_port_falls_back_instead_of_panicking() {
    // i32::MAX is parseable but PORT + 1 overflows, which panicked the debug
    // build before the fix.
    let relay = start_relay(&[], "2147483647");
    assert!(
        tcp_accepts(relay.addr),
        "cli port must win over the ignored env value"
    );
    assert!(
        tcp_accepts(relay.ws_addr),
        "websocket listener must follow the cli port"
    );
}

/// Any PORT value that is not a positive number is ignored like before the
/// overflow guard, so the CLI port (or the default) applies.
#[test]
fn unparseable_env_port_is_ignored() {
    let relay = start_relay(&[], "not-a-number");
    assert!(
        tcp_accepts(relay.addr),
        "cli port must win over the ignored env value"
    );
    assert!(
        tcp_accepts(relay.ws_addr),
        "websocket listener must follow the cli port"
    );
}

/// A value that parses but leaves the accepted range after the +1 shift is
/// refused at start-up rather than falling back to the default, matching hbbs
/// and the documented bounds.
#[test]
fn env_port_out_of_range_after_shift_is_refused() {
    // 65533 shifts to 65534, one above the accepted 3..=65533 range.
    let (mut child, _dir) = spawn_hbbr(&[], Some("65533"), true);
    let started = Instant::now();
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None => {
                assert!(
                    started.elapsed() < Duration::from_secs(10),
                    "hbbr kept running despite an out-of-range PORT env value"
                );
                sleep(Duration::from_millis(100));
            }
        }
    };
    assert!(
        !status.success(),
        "hbbr must refuse an out-of-range PORT env value"
    );
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        stderr.contains("Invalid port"),
        "refusal must explain the invalid port, stderr was: {stderr}"
    );
}
