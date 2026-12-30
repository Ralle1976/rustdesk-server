# Changelog

All notable changes of this fork on top of the upstream RustDesk server are
documented here, newest first.

## [Unreleased]

### Security

- Update rustls to 0.23.48 and replace the pinned reqwest fork with
  reqwest 0.12.28, closing the RUSTSEC-2026 advisories in the TLS stack
  (upstream PR #761).

### Fixed

- hbbs/hbbr: an idle websocket leg is no longer closed by a fixed 30 s read
  deadline, so a client that connects without sending application data stops
  reconnecting in a loop (upstream #704). A quiet leg is pinged every
  `WS_PING_INTERVAL_MS` (15 s) and dropped only when it stays silent past
  `WS_SILENCE_TIMEOUT_MS` (30 s); the pre-handshake deadline stays strict
  (`WS_HANDSHAKE_TIMEOUT_MS`, 30 s) and raw TCP legs keep their deadlines.
- hbbr: a websocket control frame that arrives before the relay request no
  longer ends the leg's wait for that request.
- hbbr: a relay pair whose client-chosen pair id was reused by a concurrent
  pair no longer leaks its per-ID quota slots. The single teardown path
  releases the ended pair's own slots while leaving the replacement's entry
  and history untouched.
- hbbr: relay pair ids are escaped before they reach the `sessions` and
  `history` console replies and the pair-up/denial log lines, so a crafted
  pair id cannot forge extra console or log lines.
- hbbs: `ALWAYS_USE_RELAY` is no longer defeated by the same-intranet shortcut.
  Peers behind the same public IP or on the same LAN were answered with
  `FetchLocalAddr` and connected directly, so a forced-relay deployment never
  saw a relay session. Such peers now take the normal punch-hole path with the
  forced-relay NAT type, and the runtime `always-use-relay` toggle applies
  without a restart (upstream issue #677).
- hbbs: the `always-use-relay` runtime console command no longer replaces the
  configured relay list with its own toggle argument. Every client was pointed
  at a relay literally named `Y` after the documented
  `printf 'always-use-relay Y' | nc 127.0.0.1 21115`; the command now only
  flips the flag, reports the new state, and rejects anything but `Y`/`N`
  without changing it.
- hbbs: reject a `PORT` outside `3..=65533` instead of truncating it to a
  wrapped `u16`, which silently served a different port than the one given.
- hbbr: reject a `PORT` outside `3..=65533` instead of overflowing on the derived
  websocket port `PORT+2`, which panicked in a debug build and wrapped to a
  privileged port in a release build. The accepted range now matches `hbbs`,
  which also refuses low ports that leave nothing sane to bind. An invalid or
  overflowing `PORT` environment value falls back to the default relay port
  instead of panicking on `PORT + 1`.
- hbbs: answer `RegisterPk` with an explicit response instead of dropping
  invalid requests silently, so clients see a definite rejection.
- hbbs: persist a peer registration before publishing the cached peer. A
  failed database write now surfaces as `SERVER_ERROR`, and an identical
  retry stays retryable instead of being acknowledged while nothing was
  persisted.
- hbbs: the DNS-free server-address validator accepts zero-padded ports
  (`…:080`) and bracketed IPv6 endpoints with a numeric scope id
  (`[fe80::1%3]:21117`) again; only a numeric zero port is rejected.
- hbbr: bound paired framed relay legs to the same 64 MiB session limit a
  websocket leg has, so an oversized frame is refused on its header instead
  of consuming unbounded memory (upstream issue #712).

### Added

- hbbs: a read-only `GET /metrics` endpoint in Prometheus text format 0.0.4
  with the `rustdesk_hbbs_*` counters: peer registrations (`register_peer_total`,
  `register_pk_total`), punch-hole and relay requests by outcome (a `result`
  label with a fixed value set) and online-status lookups
  (`online_requests_total`). No label carries a peer ID, an address or key
  material. Loopback-only on port 21121 by default; `HBBS_METRICS_PORT=0` opts
  out and `HBBS_METRICS_BIND` moves the listener. A failed bind never takes
  hbbs down.
- hbbr: an optional persistent audit sink (`AUDIT_SINK_FILE`, off by default):
  one JSON line per finished relay session, appended to the operator's file
  with owner-only permissions. Leg addresses are redacted by default
  (`AUDIT_SINK_REDACT=off` writes them in clear text — an explicit operator
  decision); announced IDs stay as the operational identity, JSON-escaped so
  a crafted id cannot forge lines. A pair whose registry entry was replaced
  by a reused pair id still gets a truthful `superseded: true` line instead
  of vanishing from a persistent trail. The in-memory history ring is
  untouched (`HISTORY_CAPACITY=0` does not disable the sink), the reserved
  sink-trait seam keeps later sinks (SQLite, syslog) startable.
- hbbr: a per-ID relay quota (`MAX_SESSIONS_PER_ID`, off by default) that caps
  concurrent relay pairs per announced client ID at pair-up. A refused pair is
  counted per reason and closed on both legs. The console `quota` (`q`)
  command reports the cap and the top IDs by live pair count and changes the
  cap at runtime; lowering it never cuts running sessions. Announced IDs are
  opaque bounded text: an empty or over-512-byte ID refuses the pair instead
  of being truncated or bucketed.
- hbbr: drain mode (`drain`/`d`, process-local, reset on restart) that stops
  new waiting legs and new pairs while live sessions keep relaying and `kill`
  keeps working, so the relay can be patched without cutting sessions.
- hbbr: a `history` (`hy`) command backed by a bounded in-memory ring
  (`HISTORY_CAPACITY`, default 512, `0` disables) that keeps finished sessions
  with pair id, both leg addresses, both announced IDs, duration, transferred
  volume and a classified end reason (`closed`/`killed`/`error`). Entries use
  the relay task's final transfer total, so sessions shorter than a usage tick
  and the tail of longer ones are no longer lost.
- hbbr: a read-only `GET /metrics` endpoint in Prometheus text format 0.0.4 on
  a dedicated listener (`METRICS_PORT`, default 21120 on `127.0.0.1`,
  `METRICS_BIND` to widen, `0` disables). It exposes session gauges, lifetime
  counters, denials split by a `reason` label, relayed bytes and build info,
  with no identity-bearing labels. The listener serves one request per
  connection, closes on a 10s read deadline, caps the request head at 2 KiB,
  allows eight concurrent connections, and a bind failure only disables
  metrics.
- Real-binary coverage of the `offline` punch-hole outcome: a peer the
  restarted server no longer holds in memory is read back from the database
  with an expired registration time and answered `OFFLINE`, which counts in
  `rustdesk_hbbs_punch_requests_total{result="offline"}` without waiting out
  the 30 s registration timeout.
- Real-binary integration tests for the guardrails: quota gating and slot
  release, lowering the cap under live sessions, drain gating and warn rate
  limiting, history end-reason classification and capacity, and the metrics
  endpoint's status codes, loopback-only binding, counter accounting and
  connection limits.
- Integration tests that run the real `hbbs` and `hbbr` binaries: explicit
  `RegisterPk` responses including storage-failure retry semantics, relay
  frame survival under malformed input, the session bound on paired relay
  legs, the `always-use-relay` console command leaving the relay list
  untouched, and forced relay routing same-public-IP peers through a punch
  hole instead of the local-address shortcut.
- Liveness and readiness probes for `hbbs` (port 21116) and `hbbr`
  (port 21117) in the Kubernetes example deployment.
- hbbr: a `sessions` (`s`) command on the loopback console that lists the
  live relay view — active sessions with pair id, both leg addresses,
  duration, transferred volume and current speed, plus unpaired legs still
  waiting for their partner. `usage` only reports sessions once they have
  finished, so there was no way to see what is relaying right now.
- hbbr: a `kill` (`k`) command on the loopback console that closes the relay
  session with the given pair id without restarting the relay. A paired
  session is signalled and torn down on both legs; a leg that is still waiting
  is dropped. The command answers `true`/`false`, so an unknown pair id is
  reported instead of silently ignored.
- hbbs: `DISABLE_UPDATE_CHECK=1|true|yes` switches off the start-up and daily
  version check against the RustDesk update API and logs one `info` line;
  anything else (including `0`, `false` and unset) keeps upstream behaviour
  with the check enabled. The default is unchanged.
- hbbs: the `rustdesk_hbbs_peers_online` gauge on the `GET /metrics` endpoint,
  a label-free count of the peers the online-status query reports as online
  (registered within the last 30 s, the built-in keep-alive peer excluded).
  hbbs resamples the count once per second, so it lags a registration or a
  timeout by at most one second.

### Changed

- The integration test harness starts every spawned `hbbs` with
  `DISABLE_UPDATE_CHECK=1` unless a test sets the variable itself, so running
  the test suite posts no version-check requests to the RustDesk update API.
  This closes the Wave 6 hygiene list: hbbs metrics on a loopback
  `GET /metrics` and the shared listener transport (slices 1–2), the
  update-check opt-out and the `peers_online` gauge (slices 3–4), and the
  offline harness default (slice 5).
- hbbs and hbbr serve their `GET /metrics` endpoint from one shared listener
  transport (`src/metrics_listener.rs`) instead of two copies of the same
  hardening rules. No behaviour change: the ports, the `METRICS_*` and
  `HBBS_METRICS_*` knobs, the `rustdesk_relay_*` and `rustdesk_hbbs_*` metric
  names, the log lines and the connection limits are unchanged.
- hbbr: a relay leg must announce a non-empty client ID of at most 512 bytes;
  an empty or over-bound ID refuses the pair and closes both legs (counted as
  a quota denial). Real clients always announce their ID, so the bound only
  rejects malformed input instead of letting it become an accounting key.
- `src/common.rs` is split into `common/{addr,args,keys,listen,updates}.rs`
  behind the existing `crate::common::*` re-exports; no behaviour change.
- The integration tests share one port reservation helper that scans outside
  the Windows ephemeral range, where WinNAT/Hyper-V reserve blocks that refuse
  a UDP bind, and they capture the spawned server's output so a failed start
  reports the server's own log.
