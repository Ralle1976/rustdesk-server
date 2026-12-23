# Wave 6 slice 1 — hbbs Prometheus metrics (`rustdesk_hbbs_*`)

First Wave 6 slice, run on `fleet/job-mxz8ok5m-d75409` on 2026-12-23.
Fork-local by design: nothing was opened, commented or pushed on
`rustdesk/rustdesk-server`, and nothing was merged to `master`.

## Why this slice

Wave 5 gave hbbr a loopback `GET /metrics` endpoint and reserved the
`rustdesk_hbbs_*` namespace (ROADMAP §4 B). Monitoring therefore still showed
half the fleet: the rendezvous server, which every client registers with, had
no counters at all (Wave 5 discovery gap 3).

## Scope

- Counters only, low-cardinality labels: peer registrations, punch-hole
  requests by outcome, relay requests by outcome, online-status lookups. No
  label carries a peer id, an address or key material.
- The Wave 5 `hbbr` listener conventions, unchanged: loopback-only by default,
  `HBBS_METRICS_PORT` (default `21121`, `0` opts out), `HBBS_METRICS_BIND` as
  the explicit way off loopback, fail-soft on a failed bind.
- Tightly scoped for upstream sync: `rendezvous_server.rs` takes eight
  one-line counter calls, the listener start and one constant, all outside
  the #758/#764/#765 hunks. `relay_server.rs` and `src/common/` are untouched.

The contract is `docs/SPEC_WALL.md` §2.4b; the checks HM1–HM13 and their
record are in `docs/ACCEPTANCE_TESTS.md`.

## What landed

| Area | Files |
|---|---|
| Counters and exposition | `src/metrics/mod.rs` |
| Hardened listener | `src/metrics/listener/mod.rs` |
| Unit tests (9) | `src/metrics/tests.rs`, `src/metrics/listener/tests.rs` |
| Counter calls | `src/rendezvous_server.rs`, `src/lib.rs` |
| Real-binary tests (5) | `tests/hbbs_metrics_endpoint.rs`, `tests/hbbs_metrics_counters.rs` |
| Test harness | `tests/common/hbbs.rs` (server process), `tests/common/protocol.rs` (messages and round trips), `tests/common/exposition.rs` (series and values) |
| Docs | `docs/SPEC_WALL.md` §2.4b, `docs/ACCEPTANCE_TESTS.md`, `docs/environment-variables.md`, `DESIGN.md`, `CHANGELOG.md`, `ROADMAP.md` |

## Decisions

1. **An hbbs-local module, not a shared `common/` transport.** The listener
   is a second copy of the relay's transport rules. Sharing it would mean
   moving code out of `relay_server.rs` or adding to `src/common/`, both of
   which this slice had to leave alone. Merging the two listeners is the
   first follow-up.
2. **Outcomes are read off the reply hbbs sends.** A punch-hole request is
   classified by the message that leaves `handle_punch_hole_request`
   (`PunchHole`, `FetchLocalAddr` or a `PunchHoleResponse` failure); a relay
   request is counted at the three exits of its handler. A new branch can
   therefore not forget to count, and every request lands in exactly one
   series.
3. **The keep-alive registration is excluded.** Unless `TEST_HBBS=no`, hbbs
   registers its own `test_hbbs` peer once per second. Counting it would
   give every server a steady registration rate without a single peer.
4. **A readiness ping no counter sees.** The test harness waits for the NAT
   listener to answer a `TestNatRequest` instead of registering a probe
   peer. A fresh server has therefore counted nothing, and the exact-value
   comparisons cannot flake on a repeated probe.

## Fork facts the slice surfaced

- Without `-k`, this fork's hbbs generates a key pair and enforces it
  (`main.rs` passes `-` as the default key), so a `PunchHoleRequest` without
  the matching licence key ends in `license_mismatch`.
- A plain `RegisterPeer` does not put a peer into the peer map; only
  `RegisterPk` does. An online lookup for a merely announced peer reports it
  as offline.
- `LICENSE_OVERUSE` is defined by the protocol but never sent by hbbs, so it
  has no series.

## Verification

`cargo test --locked --all-features`: 85 passed, 0 failed (71 before the
slice) in a Linux container with cargo 1.100.0; the two new integration
binaries repeated eight times stay green. `cargo clippy --locked
--all-features --all-targets`: no finding in changed hunks, with 1.100.0 and
with 1.97.0. Zero-leak scan of the slice diff: clean. The command table and
the check-to-test map are in `docs/ACCEPTANCE_TESTS.md`.

## Slice 2 — one shared listener transport and the `offline` outcome

Run on `fleet/job-mxzf3vwg-003eba` on 2026-12-23, fork-local like slice 1.

### Shared transport

`src/metrics/listener/mod.rs` and the listener block in `src/relay_server.rs`
were two copies of the same rules. They are now one module,
`src/metrics_listener.rs`, declared by both crate roots (`src/lib.rs` for
hbbs, `src/hbbr.rs` for hbbr); the hbbs copy under `src/metrics/listener/` is
gone. `start()` takes the port knob, its default, the bind knob, the server
name for the fail-soft warn line and a render step, which may be async because
the relay's exposition takes locks. Nothing else changed: the hardening rules,
both defaults, both env-var pairs, both metric-name sets and every log line
stay as they were.

The rules the shared transport carries, as they exist today: loopback-only by
default, an explicit bind knob to widen it, a fail-soft bind, `GET /metrics`
only with `404` for anything else, a 2 KiB request-head cap, a 10 s read
deadline and eight concurrent connections. An over-long head is closed without
a response rather than answered with a status; there is no `405`, `413` or
`431` in either implementation, and slice 2 did not add one, because that
would change what a scraper sees.

### `offline` coverage

`tests/hbbs_metrics_counters.rs` gained a real-binary check for the `offline`
outcome that needs no 30 s wait: a peer registered against one server is
asked for after that server was restarted on the same database. The restarted
process does not hold the peer in memory, so `PeerMap::get` reads it back from
the database with the expired registration time of a default `Peer`, and the
same `elapsed >= REG_TIMEOUT` branch that times out a live registration
answers `OFFLINE`. The test asserts the reply's failure and the exposition
(`offline` at 1, every other series untouched).

This covers the outcome and the counter, not a registration that actually
timed out: a live peer ageing past 30 s still has no test, because it would
cost 30 s of wall clock per run.

### Follow-ups

1. ~~Merge the hbbr and hbbs listeners into one shared transport.~~ Done in
   slice 2.
2. Gauges once they have a definition that identifies nobody, for example
   peers currently online.
3. The `offline` outcome is covered through the database-fallback path (slice
   2); a live registration timing out after 30 s is still uncovered.
4. hbbs posts a version-check request to the RustDesk update API at start-up
   and daily (`src/common/updates.rs`, upstream behaviour) and has no knob
   to switch it off. Closed in slice 3 via `DISABLE_UPDATE_CHECK`.

## Slice 3 — update-check opt-out & deferred peers_online gauge

Run on `fleet/job-mxzi8hdc-f5522c` on 2026-12-23, fork-local like the previous
slices.

### Follow-up #4: `DISABLE_UPDATE_CHECK` opt-out (done)

`hbbs` posts a version-check request to the RustDesk update API at start-up
and once per day (`src/common/updates.rs`). There was no knob to switch it off.
`DISABLE_UPDATE_CHECK=1|true|yes` (case-insensitive) now skips the check entirely
and logs one `info` line at start-up. Anything else — including `0`, `false`
and unset — keeps upstream behaviour (check enabled). The default is
unchanged, so existing deployments are unaffected.

A unit test covers the parsing: `1`/`true`/`yes` → disabled, `0`/`false`/`""`/
unset → enabled.

### Follow-up #2: `rustdesk_hbbs_peers_online` gauge (deferred)

A label-free, numeric gauge for the currently online peers (exactly the
`elapsed < REG_TIMEOUT` definition used by the online-status query) could not
be added in this slice without touching the shared metrics listener
(`src/metrics_listener.rs`, shared with `hbbr`): the exposition is rendered by
a `'static` `Fn() -> Fut` closure that has no access to the `PeerMap` living in
`RendezvousServer`. Feeding it a live peer count would require either changing
the listener's render signature (a breaking change for `hbbr`) or holding a
global `PeerMap` handle — both are larger than a small, focused diff and risky
for upstream hunks.

The gauge is documented here as deferred so a follow-up slice can pick it up
with a clean design decision on how to expose the `PeerMap` to the metrics
renderer.
