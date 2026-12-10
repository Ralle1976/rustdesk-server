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

---

## Q — per-ID relay quota

| # | Check | Observable result |
|---|---|---|
| Q1 | Default config, two clients pair and relay | no denials: `rustdesk_relay_sessions_denied_total` stays `0`; upstream behaviour unchanged |
| Q2 | `MAX_SESSIONS_PER_ID=1`; pair A↔B via relay | pair forms; a third leg pair announcing the same ID as an already-relaying leg is refused: both sockets close immediately, one `warn` log line, denied counter `+1` |
| Q3 | Same setup, pair C↔D (fresh IDs) | pair forms — the cap is per ID, not global |
| Q4 | Teardown of a capped client's session, then re-pair | pairing succeeds again (slot released); `ACTIVE_PER_ID` no longer lists the ID |
| Q5 | Console `quota` (bare) | replies with the configured cap and the per-ID active-pair ranking |
| Q6 | Console `quota 2`, then `quota` | cap reads `2`; an out-of-range value (`65536`, `abc`) leaves the cap unchanged and echoes the current value like `tb` |
| Q7 | Both legs of one pair announce the same ID | pair consumes one slot for that ID |
| Q8 | An announced ID far longer than the key bound | leg is treated per the bounded-ID rule; no unbounded growth of `ACTIVE_PER_ID` keys (assert map size stays small in a unit test) |
| Q9 | Quota denial while draining is impossible to distinguish wrongly | denials during drain count once (reason `drain`), quota gate not double-counted |

## D — drain mode

| # | Check | Observable result |
|---|---|---|
| D1 | Console `drain` (bare) on fresh relay | `DRAINING: off` |
| D2 | Console `drain on`, then bare `drain` | `DRAINING: on`; `rustdesk_relay_drain_active` scrapes as `1` |
| D3 | While draining: new pair attempt | both legs refused (sockets closed), no `SESSIONS` entry, no history entry, denied counter `+1` |
| D4 | While draining: a leg parks before drain started | it is not paired; it expires via the existing 30s waiter path |
| D5 | While draining: existing session keeps relaying | payload flows across both legs; `sessions` lists it; `kill <uuid>` still works |
| D6 | `drain off`, then new pair | pairs normally; gauge back to `0` |
| D7 | `drain restart` / `drain banana` | state unchanged, answer still the current state (mirrors `always-use-relay` rejection style) |
| D8 | Process restarts | drain state resets to `off` (documented process-local behaviour, asserted by integration test restart or by unit flag check) |

## M — metrics endpoint

| # | Check | Observable result |
|---|---|---|
| M1 | `GET /metrics` on the default listener | HTTP `200`, `Content-Type: text/plain; version=0.0.4`; every listed metric in SPEC_WALL §2.4 appears with HELP and TYPE lines |
| M2 | `POST /metrics`, `GET /`, `GET /nope` | `404`, socket closes; no console reply confusion with the loopback console arm |
| M3 | Default configuration | listener binds loopback only; a non-loopback connect (integration test binds every interface and dials the host's non-loopback address, as the existing console-denial test does) is refused |
| M4 | `METRICS_PORT=0` | no metrics listener at start-up; relay unaffected; log line states the endpoint is disabled |
| M5 | During one relayed session | `rustdesk_relay_sessions_active 1`, `rustdesk_relay_sessions_total` incremented once, `rustdesk_relay_bytes_total` grows with traffic and never decreases across a teardown |
| M6 | `rustdesk_build_info` | `version` label equals the crate version; no other labels carry identities (no IDs, no pair ids, no IPs — assert by scanning labels in a unit test) |
| M7 | Counter types | lifetime counters (`*_total`) are monotonically non-decreasing across scrape sequences in one process |

## H — session history

| # | Check | Observable result |
|---|---|---|
| H1 | Session finishes normally | `history` lists it: pair id, both leg addresses, both announced IDs, duration, transferred MB, end reason `closed`; entry survives the `usage` teardown that removes the USAGE row |
| H2 | Session ended via `kill <uuid>` | end reason `killed` |
| H3 | `history 2` / `history 50` | exactly `n` (or fewer when the ring is emptier) newest entries, newest first |
| H4 | Ring capacity `HISTORY_CAPACITY=2`, three sessions | oldest entry evicted; ring length stays 2; `rustdesk_relay_history_entries 2` |
| H5 | `HISTORY_CAPACITY=0` | no entries recorded; `history` answers empty; gauge `0` |
| H6 | `history clear` | ring empty; subsequent entries accumulate normally |
| H7 | Denied pair-up (quota/drain) | no history entry |
| H8 | Teardown error path (leg error instead of clean close) | entry still recorded with end reason `error`; no double-append when both legs fail |

## C — console & conventions (cross-feature)

| # | Check | Observable result |
|---|---|---|
| C1 | `h` help output | lists `quota`, `drain`, `history` with their short aliases per the existing style |
| C2 | All new replies | single response, plain ASCII, no trailing whitespace noise; `history` line shape is a superset of the `sessions` line shape |
| C3 | Non-loopback peer sends `drain on` / `quota 5` / `history` | no console answer (same denial the `sessions` console test proves) |
| C4 | Console stays responsive under load | commands answer while relay traffic ticks run (snapshot discipline of the existing `sessions` command preserved) |

## Verification record (build wave fills this in)

Per slice: commands run, pass/fail counts, clippy verdict, zero-leak verdict,
integration test names — appended here, honestly, before any maturity update
in the fleet roadmap.
