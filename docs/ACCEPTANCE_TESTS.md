# ACCEPTANCE TESTS — rustdesk-server Wave 5 & 6

Deterministic, observable checks for the Wave 5 features (per-ID quota, drain
mode, metrics endpoint, session history) and the Wave 6 audit sink. Each check names the observable
answer — console reply, metric line, socket behaviour — so the build wave can
turn them into unit and real-binary integration tests in the existing style
(`tests/*.rs` spawn the real binaries; unit tests drive the registries
directly). Addresses in tests use RFC 5737/3849 documentation ranges or the
loopback listener, matching the zero-leak gate.

Global gates for the build wave (every slice, before "done"):

- `cargo test --locked --all-features` — all suites green.
- `cargo clippy --locked --all-features --all-targets` — exits clean; only
  pre-existing upstream warnings outside changed hunks are acceptable.
- Zero-leak scan over the slice diff: no secrets, no absolute local paths, no
  private IPs/hostnames, no AI artifacts.

Global note on non-determinism: denials are counted per attempt in the
metrics, while denial `warn` lines are rate-limited per pair id (SPEC_WALL
§3), so retry storms stay observable in metrics without flooding the log.

---

## Q — per-ID relay quota

| # | Check | Observable result |
|---|---|---|
| Q1 | Default config, two clients pair and relay | no denials: `rustdesk_relay_sessions_denied_total{reason=…}` stays `0`; upstream behaviour unchanged |
| Q2 | `MAX_SESSIONS_PER_ID=1`; pair A↔B via relay | pair forms; a third leg pair announcing the same ID as an already-relaying leg is refused: both sockets close immediately, one `warn` log line (per the rate rule), denial counter `reason="quota"` `+1` |
| Q3 | Same setup, pair C↔D (fresh IDs) | pair forms — the cap is per ID, not global |
| Q4 | Teardown of a capped client's session, then re-pair | pairing succeeds again (slot released); `ACTIVE_PER_ID` no longer lists the ID |
| Q5 | Console `quota` (bare) | replies with the configured cap and the per-ID active-pair ranking |
| Q6 | Console `quota 2`, then `quota` | cap reads `2`; an out-of-range value (`65536`, `abc`) leaves the cap unchanged and answers the current state (fork convention) |
| Q7 | Both legs of one pair announce the same ID | pair consumes **one** slot for that ID (distinct-ID join, one increment) |
| Q8 | An announced ID that is empty or over the 512-byte bound | pair refused at the gate (counted denial, reason `quota`); `ACTIVE_PER_ID` never gains such a key (unit assert on map contents) |
| Q9 | Drain on; one pair attempt | exactly one denial counted as `rustdesk_relay_sessions_denied_total{reason="drain"} 1`; the quota gate is not evaluated (no `reason="quota"` increment) — the drain-before-quota gate order is observable in the labels |
| Q10 | Two concurrent pair-ups announcing the same ID, cap `MAX_SESSIONS_PER_ID=1` (unit test drives the gate critical section) | at most one admission; `ACTIVE_PER_ID[id]` never exceeds `1` |
| Q11 | `quota 1` while a client holds 3 live pairs, then `quota` | all 3 keep relaying; the ranking lists the ID above cap; a 4th pair attempt is denied |
| Q12 | `MAX_SESSIONS_PER_ID=abc` or `70000` in the environment | start-up falls back to default `0` with one `warn`; relay behaves unlimited (see R5) |
| Q13 | A pair ends after a later pair with the same client-chosen pair id replaced its `SESSIONS` entry | the ended pair still releases the slots it took; the replacement entry and its history stay untouched; after the replacement ends, `quota` no longer lists either ID (stage-4 fix) |

## D — drain mode

| # | Check | Observable result |
|---|---|---|
| D1 | Console `drain` (bare) on fresh relay | `DRAINING: off` |
| D2 | Console `drain on`, then bare `drain` | `DRAINING: on`; `rustdesk_relay_drain_active` scrapes as `1` |
| D3 | While draining: new pair attempt | both legs refused (sockets closed), no `SESSIONS` entry, no history entry, `denied_total{reason="drain"}` `+1` |
| D4 | While draining: a leg arrives fresh vs. a leg parked before drain started | a fresh leg is refused at park time (socket closed, counted `reason="drain"`); the leg parked before drain is not paired and expires via the existing 30s waiter path |
| D5 | While draining: existing session keeps relaying | payload flows across both legs; `sessions` lists it; `kill <uuid>` still works |
| D6 | `drain off`, then new pair | pairs normally; gauge back to `0` |
| D7 | `drain restart` / `drain banana` | state unchanged, answer still the current state (fork definite-answer convention) |
| D8 | Process restarts | drain state resets to `off` (documented process-local behaviour; asserted by integration restart or unit flag check) |
| D9 | Client retry storm during drain (same pair id re-attempting) | every attempt is counted in the metric, but at most one `warn` line per pair id while drain persists (bounded log volume) |

## M — metrics endpoint

| # | Check | Observable result |
|---|---|---|
| M1 | `GET /metrics` on the default listener | HTTP `200`, `Content-Type: text/plain; version=0.0.4`, `Connection: close`; every listed metric in SPEC_WALL §2.4 appears with HELP and TYPE lines, LF-terminated with a final LF; `sessions_denied_total` carries `reason="quota"` and `reason="drain"` samples; no timestamps |
| M2 | `POST /metrics`, `GET /`, `GET /nope` | `404`, socket closes; no console reply confusion with the loopback console arm |
| M3 | Default configuration | listener binds loopback only; a non-loopback connect is refused (integration test dials the host's non-loopback address via the `non_loopback_ipv4()` helper pattern from `tests/relay_sessions_console.rs`) |
| M4 | `METRICS_PORT=0` | no metrics listener at start-up; relay unaffected; log line states the endpoint is disabled |
| M5 | During one relayed session | `rustdesk_relay_sessions_active 1`, `rustdesk_relay_sessions_total` incremented once, `rustdesk_relay_bytes_total` grows with traffic, **includes the final partial-tick bytes** (a session shorter than one usage tick still records nonzero bytes), and never decreases across a teardown |
| M5b | `/metrics` after a completed session | `bytes_total` equals the total the session transferred (no tail loss, no wholesale `USAGE` re-add double counting) |
| M6 | `rustdesk_build_info` | `version` label equals the crate version; no other labels carry identities (no IDs, no pair ids, no IPs — assert by scanning labels in a unit test) |
| M7 | Counter types | lifetime counters (`*_total`) are monotonically non-decreasing across scrape sequences in one process |
| M8 | Slow client on the metrics listener (open socket, no request line) | connection closed by the read deadline (10s); the listener keeps serving other scrapes |
| M9 | Metrics port already occupied | relay still serves (fail-soft); one `warn` at start-up; scrape connect stays refused |
| M10 | More than 8 concurrent scrape connections | excess connections are closed promptly; the first 8 are served correctly |

## HM — hbbs metrics endpoint (Wave 6 slice 1)

The listener rules of M1–M4 and M8–M10, asserted on hbbs; the counter
semantics are specified in SPEC_WALL §2.4b. Every counter test compares the
complete thirteen-value exposition, so a request that lands in two series or in
none fails it.

| # | Check | Observable result |
|---|---|---|
| HM1 | `GET /metrics` on a fresh hbbs | HTTP `200`, `Content-Type: text/plain; version=0.0.4`, `Content-Length` equal to the body length, LF-terminated with a final LF; the thirteen series of SPEC_WALL §2.4b in exposition order, each metric with HELP and TYPE lines; every counter and the gauge `0`; `rustdesk_build_info{version="<crate version>"} 1` |
| HM2 | `POST /metrics` | `404`, socket closes |
| HM3 | Default configuration | listener on loopback only; a connect to the host's non-loopback address is refused; log line `Listening on tcp 127.0.0.1:<port> for metrics` |
| HM4 | `HBBS_METRICS_PORT=0` | no listener; hbbs still answers peers; log line `Metrics endpoint disabled (HBBS_METRICS_PORT=0)` |
| HM5 | `HBBS_METRICS_BIND=0.0.0.0` | the endpoint answers on the host's non-loopback address |
| HM6 | Metrics port already occupied | hbbs still answers peers (fail-soft); log line `Metrics listener on 127.0.0.1:<port> failed` |
| HM7 | Server idle for 2.5 s | `register_peer_total` stays `0`: the built-in keep-alive registration, sent once per second, is not counted |
| HM8 | One UDP `RegisterPeer`, one UDP and one TCP `RegisterPk` | `register_peer_total 1`, `register_pk_total 2` |
| HM9 | `PunchHoleRequest` for an unknown peer, for a loopback peer from loopback, with a wrong licence key, for a LAN peer from another address | exactly one increment of `id_not_exist`, `fetch_local_addr`, `license_mismatch`, `punch` respectively; the peer receives `FetchLocalAddr` or `PunchHole`, the asking socket a `PunchHoleResponse` |
| HM10 | `RequestRelay` for an unknown peer, with a malformed uuid, for a registered peer | exactly one increment of `not_found`, `invalid_uuid`, `forwarded`; the registered peer receives the relay request |
| HM11 | `OnlineRequest` for a registered peer | `online_requests_total 1`; the peer's state bit is set |
| HM12 | Labels | only `version` and `result`; every `result` value is one of the eight declared values (unit test over the exposition) |
| HM13 | Every counted event | each counter call advances exactly its own series; a `LICENSE_OVERUSE` reply and a non-reply message are not punch results (unit test) |
| HM14 | A peer registers its key over UDP; the server idle with only its keep-alive; a peer the restarted server reads back from the database | fresh hbbs: `peers_online 0`; after the registration `1`, within one sampling interval; `0` while only the keep-alive registers; `0` for the read-back peer, which sits in memory with an expired registration; `# TYPE rustdesk_hbbs_peers_online gauge`, no labels |

## H — session history

| # | Check | Observable result |
|---|---|---|
| H1 | Session finishes normally | `history` lists it: pair id, both leg addresses, both announced IDs, duration, transferred MB **including the final partial-tick bytes**, end reason `closed`; entry survives the `usage` teardown that removes the USAGE row |
| H2 | Session ended via `kill <uuid>` | end reason `killed` |
| H3 | `history 2` / `history 50` | exactly `n` (or fewer when the ring is emptier) newest entries, newest first |
| H4 | Ring capacity `HISTORY_CAPACITY=2`, three sessions | oldest entry evicted; ring length stays 2; `rustdesk_relay_history_entries 2` |
| H5 | `HISTORY_CAPACITY=0` | no entries recorded; `history` answers empty; gauge `0` |
| H6 | `history clear` | ring empty; subsequent entries accumulate normally |
| H7 | Denied pair-up (quota/drain) | no history entry |
| H8 | Teardown error path (leg recv error instead of clean close) | entry recorded with end reason `error` (leg recv errors classify as `error`, not as clean closes); no double-append when both legs fail (single teardown path) |
| H9 | `history clear` while a session finishes concurrently (unit test on the registry) | no panic, ring length stays consistent; the finishing entry either lands or is cleanly dropped by the clear |

## A — audit sink (Wave 6)

Deterministic checks for the persistent audit trail (`AUDIT_SINK_FILE`,
`AUDIT_SINK_REDACT`; SPEC_WALL §6 amendment). Default is off — backward
compatible with upstream.

| # | Check | Observable result |
|---|---|---|
| A1 | `AUDIT_SINK_FILE` unset (every pre-existing test's environment) | no audit file, relay behaviour unchanged — the default keeps upstream behaviour |
| A2 | One finished session with `AUDIT_SINK_FILE` set | the file gains exactly one JSON line: `ts`, `uuid`, `a`, `b`, `id_a`, `id_b`, `duration_secs`, `bytes` (final partial-tick bytes included), `reason`, `superseded`; LF-terminated; every line parses |
| A3 | Default redaction | `a`/`b` are `<redacted>`; no raw address appears in the file |
| A4 | `AUDIT_SINK_REDACT=off` | clear leg addresses are written — the documented operator opt-out |
| A5 | `AUDIT_SINK_REDACT=banana` | start-up falls back to `on` with one `warn`; with no `AUDIT_SINK_FILE` a set `AUDIT_SINK_REDACT` warns that the sink stays disabled |
| A6 | `HISTORY_CAPACITY=0` with a sink file | the ring stays empty but the sink still records — the knobs are independent |
| A7 | Pair-id reuse replaces the registry entry, the replaced pair ends | its audit line reads `superseded: true` with the pair's own announced IDs; the replacement's line stays `superseded: false` and untouched; the memory ring skips both ends for the replaced pair (stage-4 residual unchanged) |
| A8 | A pair id contains newline/control characters | the audit file stays one-intact-line-per-session (serde_json escaping), the announced IDs parse back exactly |
| A9 | The sink path is unwritable (directory) | exactly one `warn` (latch), the relay keeps serving; a later successful write disarms the latch; a failure after a success warns again |
| A9b | Concurrent session ends | every line lands intact (one line per end, no interleaving artifacts) |
| A10 | Freshly created audit file (unix) | permissions `0600` (owner-only); an existing file keeps its mode |

## W — websocket liveness (Wave 6)

Deterministic checks for the websocket keepalive on both servers (SPEC_WALL
§7). The integration test injects the timings through the environment
(`WS_PING_INTERVAL_MS=100`, `WS_SILENCE_TIMEOUT_MS=400`,
`WS_HANDSHAKE_TIMEOUT_MS=400`), so every check runs in seconds.

| # | Check | Observable result |
|---|---|---|
| W1 | A websocket leg completes the upgrade and then sends nothing for 1.7 s, several silence windows (hbbr and hbbs) | the leg stays open and receives at least one `Ping`; any other frame fails the check |
| W2 | A leg completes the upgrade and never answers a probe | closed within 3 s |
| W3 | A connection that never sends an upgrade | closed within 3 s by the pre-handshake deadline |
| W4 | A plain HTTP request without the upgrade headers | closed within 3 s |
| W5 | hbbr and hbbs after W1–W4 | both processes are still running |
| W6 | A `Ping` frame arrives on a relay leg before its `RequestRelay` | the leg keeps waiting for the request instead of ending |
| W7 | `WS_SILENCE_TIMEOUT_MS` below twice `WS_PING_INTERVAL_MS` | raised to twice the interval; a longer value is kept |
| W8 | A zero, empty, non-numeric or out-of-range timing value | not a value: the documented default is used |
| W9 | A huge `WS_PING_INTERVAL_MS` | the raised silence deadline saturates at `u64::MAX` — no wrap, no panic |

## C — console & conventions (cross-feature)

| # | Check | Observable result |
|---|---|---|
| C1 | `h` help output | lists `quota(q)`, `drain(d)`, `history(hy)` per the existing style |
| C2 | All new replies | single response, plain ASCII, no trailing whitespace noise; `history` line shape is a superset of the `sessions` line shape |
| C3 | Non-loopback peer sends `drain on` / `quota 5` / `history` | no console answer (same denial the `sessions` console test proves) |
| C4 | Console stays responsive under load | commands answer while relay traffic ticks run (snapshot discipline of the existing `sessions` command preserved) |
| C5 | Invalid args on the new commands (`quota abc`, `drain banana`, `history abc`) | each answers the current state — the fork's definite-answer convention, deliberately deviating from the silent upstream setters (`tb abc`), documented in SPEC_WALL §2.3 |
| C6 | A pair id contains newline/control characters | `sessions` and `history` escape it (`\x..`), so no forged reply lines appear; the pair-up/denial log lines carry the escaped id (stage-4 fix) |

## R — restart & environment

| # | Check | Observable result |
|---|---|---|
| R1 | Process restart with drain on before restart | `DRAINING: off` after restart; documented process-local behaviour |
| R2 | Restart after live `quota 5` (env unset) | cap back to default `0`; the live override is gone (start-up config only) |
| R3 | Restart after sessions recorded | `history` empty (memory-only by design) |
| R4 | Restart | lifetime counters (`*_total`) reset to `0` — standard Prometheus reset semantics; dashboards must treat restarts accordingly |
| R5 | Invalid env values (`MAX_SESSIONS_PER_ID=abc`, `HISTORY_CAPACITY=-3`, `METRICS_PORT=banana`) | start-up falls back to the documented default with one `warn`; relay unaffected |
| R6 | `METRICS_PORT=0` while `METRICS_BIND` is set | metrics disabled; the bind value is irrelevant |

## Verification record — Wave 5 build wave

Run on the stage-3 branch (`fleet/job-mxhfmqxd-cdc1ea`) on 2026-12-10, from the
repository root. Nothing was merged, tagged or deployed by this stage.

| Command | Observed result |
|---|---|
| `cargo test --locked --all-features` | **68 passed, 0 failed**: 18 lib, 34 hbbr unit (13 new), 16 real-binary integration (5 new) |
| `cargo clippy --locked --all-features --all-targets` | no findings in the changed hunks; the two remaining `relay_server.rs` findings (websocket handshake callback error size, websocket `recv` error construction) and the `rendezvous_server.rs` / `tests/protobuf_recursion.rs` warnings are pre-existing upstream code outside this slice |
| Zero-leak scan of the slice diff | clean: no secrets, no absolute local paths, no private IPs/hostnames, no AI artifacts; tests use RFC 5737 documentation addresses and loopback |
| Diff scope | semantic only — `src/relay_server.rs`, four new integration tests, the shared test harness, and the docs; no formatting-only changes |

Per-slice evidence (check id → where it is asserted):

### Quota (Q1–Q12)

- Q1/Q2/Q3/Q4/Q7 — `relay_quota_console::quota_console_gates_pair_ups_per_announced_id`
- Q5/Q6 — `quota_command_answers_query_setter_and_invalid_arguments`
- Q8 — `quota_gate_refuses_invalid_and_over_bound_ids`
- Q9 — `drain_gate_refuses_before_the_quota_gate`
- Q10 — `concurrent_pair_ups_cannot_exceed_the_cap`
- Q11 — `relay_quota_console::lowering_the_quota_never_cuts_live_sessions`
- Q12/R5 — `invalid_env_values_fall_back_with_the_documented_default`

### Drain (D1–D9)

- D1/D2/D3/D4/D5/D6/D7/D9 —
  `relay_drain_console::drain_mode_gates_new_legs_and_keeps_live_sessions`:
  console states and invalid arguments, live-session relay during drain,
  park-time refusal of fresh legs, pair-up refusal of a leg parked before
  drain, `denied_total{reason="drain"} == 5` after three retries plus the two
  other denials, exactly one warn line for the retry storm, recovery after
  `drain off`.
- D8/R1 — process-local by construction (start-up flag, no persistence); the
  integration test asserts a fresh process starts at `DRAINING: off`.

### Metrics (M1–M10)

- M1/M2/M5/M5b/M6/M7 — `relay_metrics_endpoint::metrics_endpoint_serves_loopback_scrapes_and_counts_relay_traffic`
  (exposition, 200/404, per-tick bytes, final tail `bytes_total == 98304`
  exactly once, history gauge after teardown)
- M3 — same test: a dial to the host's non-loopback address is refused
- M4 — same test: `METRICS_PORT=0` disables the listener and the log states it
- M8 — same test: a silent connection is closed by the read deadline and the
  listener keeps serving
- M9 — same test: an occupied metrics port leaves the relay serving with one
  warn
- M10 — same test: eight held connections occupy the limit, a ninth to
  twelfth are closed without a response
- Exposition/label discipline — `metrics_exposition_is_complete_and_label_disciplined`,
  `only_get_metrics_is_served`

### History (H1–H9)

- H1/H2/H3/H4/H5/H6/H8 —
  `relay_history_console::history_records_finished_sessions_with_end_reason_and_traffic`:
  `closed` with `0.06MB` for a sub-tick session, `killed` via console,
  capacity-2 eviction and order, `history 1`, invalid argument, `clear`, one
  recorded entry with `HISTORY_CAPACITY=0` asserted at the registry level, and
  an abrupt websocket drop classified as `error`.
- H7 — same test: a quota-denied pair leaves no history entry.
- H9 — `history_clear_is_safe_while_sessions_finish` (concurrent appends and
  `clear` on the registry; no panic, ring stays within capacity).

### Restart & environment (R2–R6)

- R2/R3/R4 — start-up-only configuration and in-memory state by construction;
  the integration tests assert the fresh-process defaults (`cap` from env,
  empty history, counters at `0`).
- R5 — `invalid_env_values_fall_back_with_the_documented_default`
- R6 — `METRICS_PORT=0` short-circuits before `METRICS_BIND` in
  `start_metrics_listener`; covered by the M4 integration check.

### Implementation notes (honest)

- The quota-key normalization (§2.2) refuses empty and over-bound announced
  IDs unconditionally. Existing test legs that paired with an empty
  `RequestRelay.id` now announce an ID like real clients do.
- A websocket leg dropped without a close frame is a transport failure and is
  classified `error` (H8); `closed` requires an orderly close on both legs,
  which the history test drives with a close frame plus TCP FIN.
- The test harness now reserves port neighborhoods through a cross-process
  lock and state file: the relay listeners set `SO_REUSEPORT` on Unix, so two
  test relays could otherwise share a port and answer the same console from
  different processes.

No maturity update is implied by this record beyond "the four Wave 5 features
are implemented and verified on the stage-3 branch"; the release tag and the
upstream PR sync remain `waiting_go`.

## Verification record — Wave 5 stage-4 cross-audit

Run on `fleet/job-mxhh202r-ce4285` on 2026-12-10, from the repository root,
building on the stage-3 tree (`7706cf9`). Nothing was merged, tagged or
deployed by this stage.

| Command | Observed result |
|---|---|
| `cargo test --locked --all-features` (stage-3 baseline) | 68 passed, 0 failed |
| `cargo test --locked --all-features` (after the stage-4 fixes) | **71 passed, 0 failed**: 18 lib, 36 hbbr unit (2 new), 17 real-binary integration (1 new) |
| `cargo clippy --locked --all-features --all-targets` | exits clean; the only `relay_server.rs` findings are the two pre-existing upstream warnings outside the changed hunks |
| E2E smoke (real hbbr, loopback console + scrape) | console answers `h`/`quota`/`quota abc`/`drain`/`drain on|off`; scrape is 200 with format 0.0.4, final LF and `rustdesk_build_info{version="1.1.17"}`; `POST /metrics` and `GET /nope` answer 404; listeners are the relay port, the derived websocket port and `127.0.0.1:<METRICS_PORT>`; a non-loopback metrics dial is refused |
| Zero-leak scan of the stage-4 diff | clean: no secrets, no absolute local paths, no private IPs/hostnames, no AI artifacts |

Stage-4 evidence (check id → where it is asserted):

- Q13 — `relay_server::tests::reused_pair_id_still_releases_its_quota_slots`
  and `relay_quota_console::reused_pair_id_releases_quota_slots` (real
  binary: two live pairs share one pair id, both end, the ranking clears)
- C6 — `relay_server::tests::console_views_escape_control_characters_in_pair_ids`
  (`sessions` and `history`); the four escaped log sites use the same tested
  `display_id` helper
- Q1–Q12, D1–D9, M1–M10, H1–H9, C1–C5, R1–R6 — unchanged from the stage-3
  record above and still green in the full suite

Honest notes: the independent audit was run twice because the first pass
exhausted its answer budget after the accounting finding; the narrowed second
pass confirmed the injection finding and reported no further defect. The
desktop/mobile visual check is not applicable — this repository has no UI,
3D or game surface; the operator surfaces are the text transcripts above.

## Verification record — Wave 6 audit sink

Date: 2026-12-21 · branch: `fleet/job-mxx9h96r-ded7b0` · base: master `7c490b7`.
Recorded before the hbbs metrics slices below, which is why the slice
numbering of that work does not continue here.

| Gate | Observed result |
|---|---|
| `cargo test --locked --all-features` | **79 passed, 0 failed**: 18 lib, 41 hbbr unit (5 new audit-sink unit tests), 20 integration across 15 files (3 new `relay_audit_sink` tests) |
| `cargo clippy --locked --all-features --all-targets` | clean in every changed hunk; the two pre-existing upstream findings remain (`relay_server.rs:1129`, `relay_server.rs:2265`, unmodified code) |
| Zero-leak scan of the slice diff | PASS — test literals are RFC 5737 documentation ranges (`203.0.113.x`, `192.0.2.x`), no private-range or real addresses, no absolute local paths, no secrets, no AI artifacts |

Check id → where it is asserted:

- A1 (default off) — `audit_sink::tests::from_env_defaults_to_disabled_when_unset`
  plus the whole integration suite running without `AUDIT_SINK_FILE`.
- A2/A3/A7 — the three tests in `tests/relay_audit_sink.rs`: default
  redaction with ring independence (`HISTORY_CAPACITY=0`), `off` opt-out,
  superseded truth on pair-id reuse.
- A4/A9/A9b — `from_env` parsing, the warn-latch flip/recover unit test, and
  the 8-thread concurrent-append unit test.
- A8 — `audit_line_stays_one_json_object_for_hostile_ids` (newline, control
  char and backslash pair ids stay one intact JSON object each).
- A5 — frozen-env-contract discipline (one warn, documented fallback) for an
  invalid `AUDIT_SINK_REDACT` and for the set-without-file misconfiguration
  hint; same `log::warn!` pattern as the Wave 5 knobs.
- A10 (0600) — implemented in `FileSink::record` via `OpenOptionsExt`;
  verified by inspection, not machine-asserted (mode checks are
  platform-dependent).
- A1–A10 apply to hbbr only; Q/D/M/H/C/R checks are unchanged and still
  green in the full suite.

Honest notes: the 0600 mode applies to files the sink creates itself; an
operator-managed file keeps its own mode. The superseded integration test
(A7) proves the pairing leg's teardown ordering through the console quota
answer (`a3-tcp2: 1`) instead of timing, so it is not racy on slow machines.
The stage-4 cross-audit was NOT re-run for this slice; its findings are
pre-dated by the new superseded-truth audit line, which the stage-5 record
lists as the open follow-up this stage closes.

## Verification record — Wave 6 slice 1 (hbbs metrics)

Run on `fleet/job-mxz8ok5m-d75409` on 2026-12-23, on top of the stage-5
handover commit (`7c490b7`). Nothing was merged, tagged, deployed or
published, and the upstream repository was not touched.

Two defects in the shared test harness surfaced before the slice itself and
are fixed in their own commits: the port reservation could place a relay on
its own default metrics listener (`331ac0b`), and the UDP readiness probe
spent its whole poll budget on a connection reset while hbbs was not
listening yet (`413641a`).

| Command | Observed result |
|---|---|
| `cargo test --locked --all-features` (Linux, `rust:1-bookworm`, cargo 1.100.0) | **85 passed, 0 failed**: 27 hbbs lib unit (9 new), 36 hbbr unit, 22 real-binary integration (5 new: 3 endpoint, 2 counters) |
| The two new integration binaries, repeated 8× | green every time (40 test runs) |
| `cargo clippy --locked --all-features --all-targets` (cargo 1.100.0 on Linux, 1.97.0 on the Windows host) | exits clean; no finding in `src/metrics/`, the new tests or an inserted line of `rendezvous_server.rs` |
| `cargo check --locked --all-features --all-targets` (1.97.0, Windows host) | exits clean |
| Zero-leak scan of the slice diff | clean: `127.0.0.1` and `0.0.0.0` are the only addresses, no secrets, no absolute local paths, no private IPs/hostnames, no AI artifacts |

Evidence (check id → asserted in):

- HM1, HM2, HM3 — `hbbs_metrics_endpoint::exposition_is_text_format_004_on_loopback_by_default`
- HM4, HM6 — `hbbs_metrics_endpoint::endpoint_is_opt_out_and_never_takes_hbbs_down`
- HM5 — `hbbs_metrics_endpoint::bind_override_moves_the_endpoint_off_loopback`
- HM7–HM11 — `hbbs_metrics_counters::requests_land_in_exactly_one_series`
  (HM7; HM9 unknown peer and loopback; HM10 `not_found` and `invalid_uuid`;
  HM11) and `hbbs_metrics_counters::punch_and_relay_outcomes_for_a_peer_on_another_address`
  (HM9 wrong key and LAN punch; HM10 `forwarded`)
- HM12, HM13 — `metrics::tests`; the listener rules of M8–M10 —
  `metrics::listener::tests`
- HM14 — `hbbs_metrics_endpoint::peers_online_follows_the_key_registration`
  (fresh and registered), `hbbs_metrics_counters::requests_land_in_exactly_one_series`
  (keep-alive only) and `hbbs_metrics_counters::a_peer_the_restarted_server_does_not_hold_is_offline`
  (read back with an expired registration); the gauge type and its last-count
  semantics — `metrics::tests::peers_online_shows_the_last_count`

Honest notes:

- The suite ran in a Linux container. On the Windows build host the stable
  toolchain (rustc 1.100.1) crashes with an access violation while compiling
  the hbbs lib, and a listening `hbbs.exe` triggers the OS firewall prompt, so
  the host only ran `cargo check` and `cargo clippy` with 1.97.0.
- `rendezvous_server.rs` was not split, as the slice demanded. It takes eight
  one-line counter calls, the listener start and one constant in place of the
  keep-alive peer id literal, all outside the upstream hunks (#758/#764/#765).
- Two pre-existing clippy findings sit next to inserted lines in
  `rendezvous_server.rs` (a redundant `trace!` reference, a manual `div_ceil`).
  They are on untouched lines and were left alone.
- Fork facts the tests had to respect: without `-k`, hbbs in this fork
  generates a key pair and enforces it, so a `PunchHoleRequest` with the wrong
  licence key is counted as `license_mismatch`; and a plain `RegisterPeer`
  does not put a peer into the peer map — only `RegisterPk` does.
- The `offline` series has no integration check: hbbs answers `OFFLINE` only
  for a registered peer that has not refreshed for 30 s (`REG_TIMEOUT`), too
  slow for a test in this style. Its classification is covered by HM13.

## Verification record — branch consolidation

Date: 2026-12-30 · branch: `fleet/job-myaau9bv-d69289` · base: master
`f85a083`. Nothing was merged, tagged, deployed or published; the chain waits
for the owner's merge into `master`.

Four fork branches were consolidated in one chain of merge commits, in this
order: `fleet/job-mxybw9dd-fc7825` (#757 regression test),
`fleet/job-mxycs0xy-ec7bc8` (#712 frame-survival coverage),
`fleet/job-mxybd7k9-07ec28` (websocket keepalive, #704) and
`fleet/job-mxx9h96r-ded7b0` (audit sink). The first three merges were clean.
The fourth conflicted in five documentation files only (CHANGELOG, ROADMAP,
this file, SPEC_WALL and an add/add on the Wave 6 note); each was resolved as
the union of both sides, and the Wave 6 note keeps both handovers as sections
of one document.

That union is one of statements, not of lines. Where both sides described one
status at different times — the test counts, hbbs metrics "reserved but
unbuilt" against built, slice 1 "not merged" against on `master` — the newer
statement replaced the older one. The audit sink's "stage 1" headings lost a
name the hbbs metrics slices had taken as well, and its handover moved one
heading level down when it became a section of the Wave 6 note. The merge was
then read against each parent line by line. Of the five files it removed 6
lines against the first parent (ROADMAP 4, this file 2) and 22 against the
audit-sink parent (ROADMAP 12, this file 3, SPEC_WALL 2, the Wave 6 note 5);
every one is one of those replacements, and no source file was touched by
hand.

Found and fixed while consolidating: the keepalive's silence clamp multiplied
the ping interval by two unchecked — a panic in a debug build (`attempt to
multiply with overflow`), a wrapped deadline in release — on a huge
`WS_PING_INTERVAL_MS`. The clamp saturates now (W9, red → green). `Liveness`
also gained the `Default` implementation clippy asks for, and a test pins the
runtime side of that extreme: with a `u64::MAX` interval the probe timer
neither fires nor panics.

| Command | Observed result |
|---|---|
| `cargo test --locked --all-features --no-fail-fast` (Linux, cargo 1.101.0) | **124 passed, 0 failed, 0 ignored**: 38 hbbs lib unit, 55 hbbr unit, 31 real-binary integration — up from 101 on `master`; no test removed |
| `cargo clippy --locked --all-features --all-targets` | 113 findings in 53 kinds, the identical multiset as on `master`: no finding in a changed hunk |
| Mutation checks, six cycles, sources restored byte-identical after each | keepalive ping removed → W1 red on hbbr and hbbs (the idle leg is dropped as dead); silence deadline removed → W2 red on both; both removed → W1 red ("the server never probed the idle leg"); paired session bound lifted → `relay_session_bound` red; superseded audit line removed → A7 red; pre-pair relay request bound lifted → `relay_frame_survival` red ("hbbr kept the connection open"); probe timer made immediate → W9 red ("must not tick within 50 ms"). No other test moved. |
| `git grep -n -E '^(<<<<<<<\|>>>>>>>) '` | no conflict marker; `Cargo.lock`, `Cargo.toml` and the `hbb_common` pin unchanged |
| Zero-leak scan of every added line (1,952 lines) | clean: no secrets, no absolute local paths, no private IPs or hostnames, no personal data, no AI artifacts |

Check id → where it is asserted:

- W1–W5 — `ws_idle_keepalive::hbbr_keeps_an_idle_websocket_leg_alive` and
  `ws_idle_keepalive::hbbs_keeps_an_idle_websocket_leg_alive` (real binaries)
- W6 — `relay_server::ws_liveness_tests::control_frame_before_the_relay_request_keeps_the_leg_waiting`
- W7 — `common::ws::tests::clamp_silence_raises_a_short_timeout_and_keeps_a_long_one`
- W9 — `common::ws::tests::clamp_silence_does_not_wrap_on_a_huge_ping_interval`,
  `common::ws::tests::a_huge_interval_neither_fires_nor_panics`
- W8 — `common::ws::tests::parse_ms_keeps_positive_values_and_rejects_everything_else`
- The `warn` lines behind W7 and W8 are code, not asserted by a test.

Honest notes:

- The three timing knobs accept any positive number of milliseconds. Only the
  overflow is fixed. An upper bound is an open operator decision, and so is a
  lower one: `WS_PING_INTERVAL_MS=1` probes every millisecond and drops a leg
  that answers slower than the clamped 2 ms.
- `FileSink::record` opens and writes the audit file synchronously on the
  calling thread: one small append per finished session, on the tokio worker
  that tears the session down. That is deliberate (an operator can rotate the
  file under a running relay) and fine on a local disk; on a slow network
  file system every session end would stall that worker.
- The suite ran on Linux only. The host had no OpenSSL headers, so the build
  used a user-space prefix (`OPENSSL_DIR`); nothing in the tree depends on
  it, and no listener binary was started on the Windows build host.
- `docs/fleet-job-mxybw9dd-fc7825.md`, a job note of the #757 branch, was
  left out of the merge on purpose: a job handover, not project documentation.
- The two upstream ports `fleet/job-mxxvi6sb-7df899/pr764` and `/pr765` were
  not merged; the upstream sync stays `waiting_go`. Each conflicts with the
  consolidated state: pr764 (a failed registration stays retryable) in
  `src/peer.rs` and `tests/register_pk_response.rs`, pr765 (the frame-survival
  inputs through the relay path) in `tests/relay_frame_survival.rs` and
  `tests/relay_session_bound.rs`. What pr764 fixes is on this branch in the
  fork's own implementation — a registration is published only after it was
  persisted, and `register_pk_requests_are_answered_explicitly` covers the
  failed write and the retry — and what pr765 asserts is covered by the
  frame-survival test (the pre-pair bound cycle above).
- Second opinion: a cross-family review as 25 calibrated yes/no questions
  over the merge diffs, the sources and the documents. The open-ended reviews
  before it returned nothing: two reviewer workers of other model families did
  not start, and a reasoning model gave no answer on four attempts.
  The four control questions were answered correctly. Of 18 defect claims 15
  scored below 0.05. Of the other three, the two "removed lines" claims are
  true and are the statement union described above; the third — the keepalive
  tests would survive a removed silence deadline — contradicts the mutation
  evidence: without `is_dead()` both go red.
