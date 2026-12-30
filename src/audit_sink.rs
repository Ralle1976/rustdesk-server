//! The Wave 6 audit sink: finished relay sessions land in a persistent,
//! operator-configured sink besides the in-memory history ring. Default is
//! off — unset `AUDIT_SINK_FILE` keeps the relay memory-only, so this slice
//! is backward compatible with the upstream behaviour (SPEC_WALL §3 gated
//! disk persistence behind a redaction policy, which `FileSink` implements).

use hbb_common::log;
use std::{
    io::Write,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        RwLock,
    },
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

/// The lifetime facts of one finished relay session. The strings are
/// borrowed, so the relay hands over its own `HistoryEntry` contents without
/// an ownership change. `a` is the pairing leg, `b` the parked leg.
pub struct AuditRecord<'a> {
    pub uuid: &'a str,
    pub a: SocketAddr,
    pub b: SocketAddr,
    pub id_a: &'a str,
    pub id_b: &'a str,
    pub duration_secs: u64,
    pub bytes: u64,
    pub reason: &'static str,
    /// Set for a pair whose `SESSIONS` entry was replaced by a concurrent
    /// pair with the same client-chosen pair id: the pair still relays and
    /// still releases its own quota slots, and the audit trail keeps the
    /// truth instead of silently dropping the session.
    pub superseded: bool,
}

/// Where finished sessions land besides the memory ring (the Wave 6 audit
/// sink). The JSONL file sink ships in V1; the trait stays the reserved seam
/// for later sinks (SPEC_WALL (B) hooks, e.g. SQLite or syslog).
pub trait AuditSink: Send + Sync {
    fn record(&self, record: &AuditRecord<'_>);
}

/// One `warn` per failing sink across the process: a broken path or a full
/// disk must not flood the log, and a successful write re-arms the latch.
static AUDIT_SINK_FAILED: AtomicBool = AtomicBool::new(false);

/// The configured sink; unset keeps the relay memory-only (upstream
/// behaviour). Set once at start-up from the environment.
static AUDIT_SINK: RwLock<Option<Arc<dyn AuditSink>>> = RwLock::new(None);

/// Sets the process-wide sink; called once at start-up from the environment.
pub fn init(sink: Option<Arc<dyn AuditSink>>) {
    *AUDIT_SINK.write().unwrap_or_else(|err| err.into_inner()) = sink;
}

/// Hands one finished session to the configured sink, the same moment the
/// ownership-checked teardown appends the history entry. A pair whose
/// `SESSIONS` entry was replaced by a reused pair id stays out of the ring
/// (the documented stage-4 residual) but gets its audit line with
/// `superseded: true`, so an attacker cannot erase their own trail by
/// racing a same-pair-id pair.
pub fn record(record: &AuditRecord<'_>) {
    let sink = AUDIT_SINK
        .read()
        .unwrap_or_else(|err| err.into_inner())
        .clone();
    if let Some(sink) = sink {
        sink.record(record);
    }
}

/// Builds the sink from the start-up environment (the frozen env contract:
/// invalid values fall back to the documented default with one warn line).
/// Unset or empty `AUDIT_SINK_FILE` keeps the relay memory-only; a set
/// `AUDIT_SINK_REDACT` without a file is a misconfiguration hint, because
/// the path doubles as the on/off switch.
pub fn from_env() -> Option<Arc<dyn AuditSink>> {
    let path = crate::common::get_arg_opt("AUDIT_SINK_FILE").filter(|p| !p.is_empty())?;
    let redact = match crate::common::get_arg_opt("AUDIT_SINK_REDACT") {
        None => true,
        Some(v) => match v.as_str() {
            "on" => true,
            "off" => false,
            _ => {
                log::warn!("Invalid AUDIT_SINK_REDACT={v}, keeping redacted addresses");
                true
            }
        },
    };
    log::info!(
        "Audit sink {} (redacted addresses: {})",
        path,
        redact_on_off(redact)
    );
    Some(Arc::new(FileSink {
        path: PathBuf::from(path),
        redact,
    }))
}

/// The sink stays disabled, but a set `AUDIT_SINK_REDACT` tells the operator
/// they expected it on — that expectation must not fail silently.
pub fn warn_misconfigured_env() {
    if let Some(v) = crate::common::get_arg_opt("AUDIT_SINK_REDACT") {
        if !v.is_empty() {
            log::warn!(
                "AUDIT_SINK_REDACT={v} is set but AUDIT_SINK_FILE is unset; the audit sink stays disabled"
            );
        }
    }
}

fn redact_on_off(redact: bool) -> &'static str {
    if redact {
        "on"
    } else {
        "off"
    }
}

/// The JSONL audit file sink. One JSON object per finished session, appended
/// with one open-per-write so an operator rotating the file (move/delete
/// while the relay runs) cannot wedge the sink: the next record simply
/// recreates it. Created files get owner-only permissions (0600) — the file
/// carries announced IDs even when the addresses are redacted.
struct FileSink {
    path: PathBuf,
    /// Redaction policy (SPEC_WALL §3: IPs are personal data): addresses go
    /// out as a placeholder by default; `AUDIT_SINK_REDACT=off` is the
    /// operator's documented opt-out.
    redact: bool,
}

impl FileSink {
    /// One compact JSON line, LF-terminated. serde_json escapes the
    /// attacker-chosen ids, so a crafted pair id cannot forge extra lines.
    fn line(&self, record: &AuditRecord<'_>) -> String {
        let addr_str = |addr: &SocketAddr| {
            if self.redact {
                "<redacted>".to_owned()
            } else {
                addr.to_string()
            }
        };
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let record = serde_json::json!({
            "ts": ts,
            "uuid": record.uuid,
            "a": addr_str(&record.a),
            "b": addr_str(&record.b),
            "id_a": record.id_a,
            "id_b": record.id_b,
            "duration_secs": record.duration_secs,
            "bytes": record.bytes,
            "reason": record.reason,
            "superseded": record.superseded,
        });
        format!("{record}\n")
    }
}

impl AuditSink for FileSink {
    fn record(&self, record: &AuditRecord<'_>) {
        let line = self.line(record);
        let mut options = std::fs::OpenOptions::new();
        options.append(true).create(true);
        // A freshly created audit file must not be readable by other local
        // users; an existing file keeps the mode its owner chose.
        #[cfg(unix)]
        options.mode(0o600);
        let written = options
            .open(&self.path)
            .and_then(|mut file| file.write_all(line.as_bytes()));
        match written {
            Ok(()) => AUDIT_SINK_FAILED.store(false, Ordering::SeqCst),
            Err(err) => {
                if !AUDIT_SINK_FAILED.swap(true, Ordering::SeqCst) {
                    log::warn!(
                        "Audit sink {} write failed: {err}; further failures stay silent until a write succeeds",
                        self.path.display()
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::tokio;

    // Serializes the sink tests: they share the process-wide write latch.
    lazy_static::lazy_static! {
        static ref SINK_TEST_LOCK: tokio::sync::Mutex<()> = Default::default();
    }

    fn sample_record<'a>(
        uuid: &'a str,
        id_a: &'a str,
        reason: &'static str,
    ) -> AuditRecord<'a> {
        AuditRecord {
            uuid,
            a: "203.0.113.7:40001".parse().unwrap(),
            b: "203.0.113.8:40002".parse().unwrap(),
            id_a,
            id_b: "id-b",
            duration_secs: 7,
            bytes: 65_536,
            reason,
            superseded: false,
        }
    }

    #[tokio::test]
    async fn audit_line_stays_one_json_object_for_hostile_ids() {
        let _guard = SINK_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let sink = FileSink {
            path: dir.path().join("audit.jsonl"),
            redact: true,
        };
        let closed = sample_record("pair\nid", "bad\x01id", "closed");
        let killed = sample_record("pair\\id", "id-a", "killed");
        sink.record(&closed);
        sink.record(&killed);
        let raw = std::fs::read_to_string(&sink.path).unwrap();
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(
            lines.len(),
            2,
            "a crafted pair id must not forge extra lines: {raw}"
        );
        let closed_value: serde_json::Value = serde_json::from_str(lines[0])
            .unwrap_or_else(|err| panic!("not json: {err}: {}", lines[0]));
        assert_eq!(closed_value["uuid"], "pair\nid");
        assert_eq!(closed_value["a"], "<redacted>");
        assert_eq!(closed_value["reason"], "closed");
        assert_eq!(closed_value["superseded"], false);
        assert_eq!(closed_value["bytes"], 65_536);
        assert!(closed_value["ts"].as_u64().unwrap() > 0);

        let killed_value: serde_json::Value = serde_json::from_str(lines[1])
            .unwrap_or_else(|err| panic!("not json: {err}: {}", lines[1]));
        assert_eq!(killed_value["reason"], "killed");
        assert_eq!(killed_value["id_a"], "id-a");
    }

    #[tokio::test]
    async fn audit_line_redact_off_keeps_clear_addresses() {
        let _guard = SINK_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let sink = FileSink {
            path: dir.path().join("audit.jsonl"),
            redact: false,
        };
        let record = sample_record("plain", "clear-id", "closed");
        sink.record(&record);
        let raw = std::fs::read_to_string(&sink.path).unwrap();
        assert!(
            raw.contains("203.0.113.7:40001"),
            "the clear pairing-leg address is missing"
        );
        assert!(
            raw.contains("203.0.113.8:40002"),
            "the clear parked-leg address is missing"
        );
    }

    #[tokio::test]
    async fn concurrent_session_ends_append_distinct_intact_lines() {
        let _guard = SINK_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let sink = Arc::new(FileSink {
            path: dir.path().join("audit.jsonl"),
            redact: true,
        });
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let sink = Arc::clone(&sink);
                std::thread::spawn(move || {
                    sink.record(&sample_record(&format!("concurrent-{i}"), "id-a", "closed"));
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("a sink thread panicked");
        }
        let raw = std::fs::read_to_string(&sink.path).unwrap();
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(
            lines.len(),
            8,
            "every concurrent end must leave one intact line: {raw}"
        );
        for (i, line) in lines.iter().enumerate() {
            let value: serde_json::Value = serde_json::from_str(line)
                .unwrap_or_else(|err| panic!("line {i} is not json: {err}: {line}"));
            assert!(
                value["uuid"].as_str().unwrap_or_default().starts_with("concurrent-"),
                "line {i} carries the wrong session: {line}"
            );
        }
    }

    #[tokio::test]
    async fn audit_sink_warn_latch_flips_and_recovers() {
        let _guard = SINK_TEST_LOCK.lock().await;
        AUDIT_SINK_FAILED.store(false, Ordering::SeqCst);
        let dir = tempfile::tempdir().unwrap();
        // A directory cannot be opened for append, so this sink always fails.
        let broken = FileSink {
            path: dir.path().to_path_buf(),
            redact: true,
        };
        let good = FileSink {
            path: dir.path().join("audit.jsonl"),
            redact: true,
        };
        broken.record(&sample_record("latch-a", "id-a", "closed"));
        assert!(
            AUDIT_SINK_FAILED.load(Ordering::SeqCst),
            "a failed write must arm the latch"
        );
        broken.record(&sample_record("latch-b", "id-a", "closed"));
        assert!(
            AUDIT_SINK_FAILED.load(Ordering::SeqCst),
            "the latch must stay armed while writes keep failing"
        );
        good.record(&sample_record("latch-c", "id-a", "closed"));
        assert!(
            !AUDIT_SINK_FAILED.load(Ordering::SeqCst),
            "a successful write must disarm the latch"
        );
        broken.record(&sample_record("latch-d", "id-a", "closed"));
        assert!(
            AUDIT_SINK_FAILED.load(Ordering::SeqCst),
            "a failure after a success must warn again"
        );
    }

    #[test]
    fn from_env_defaults_to_disabled_when_unset() {
        assert!(from_env().is_none());
    }
}
