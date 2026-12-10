# ACCEPTANCE TESTS — rustdesk-server Wave 5

Deterministic, observable checks for the Wave 5 features (per-ID quota, drain
mode, metrics endpoint, session history). Each check names the observable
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

## C — console & conventions (cross-feature)

| # | Check | Observable result |
|---|---|---|
| C1 | `h` help output | lists `quota(q)`, `drain(d)`, `history(hy)` per the existing style |
| C2 | All new replies | single response, plain ASCII, no trailing whitespace noise; `history` line shape is a superset of the `sessions` line shape |
| C3 | Non-loopback peer sends `drain on` / `quota 5` / `history` | no console answer (same denial the `sessions` console test proves) |
| C4 | Console stays responsive under load | commands answer while relay traffic ticks run (snapshot discipline of the existing `sessions` command preserved) |
| C5 | Invalid args on the new commands (`quota abc`, `drain banana`, `history abc`) | each answers the current state — the fork's definite-answer convention, deliberately deviating from the silent upstream setters (`tb abc`), documented in SPEC_WALL §2.3 |

## R — restart & environment

| # | Check | Observable result |
|---|---|---|
| R1 | Process restart with drain on before restart | `DRAINING: off` after restart; documented process-local behaviour |
| R2 | Restart after live `quota 5` (env unset) | cap back to default `0`; the live override is gone (start-up config only) |
| R3 | Restart after sessions recorded | `history` empty (memory-only by design) |
| R4 | Restart | lifetime counters (`*_total`) reset to `0` — standard Prometheus reset semantics; dashboards must treat restarts accordingly |
| R5 | Invalid env values (`MAX_SESSIONS_PER_ID=abc`, `HISTORY_CAPACITY=-3`, `METRICS_PORT=banana`) | start-up falls back to the documented default with one `warn`; relay unaffected |
| R6 | `METRICS_PORT=0` while `METRICS_BIND` is set | metrics disabled; the bind value is irrelevant |

## Verification record (build wave fills this in)

Per slice: commands run, pass/fail counts, clippy verdict, zero-leak verdict,
integration test names — appended here, honestly, before any maturity update
in the fleet roadmap.
