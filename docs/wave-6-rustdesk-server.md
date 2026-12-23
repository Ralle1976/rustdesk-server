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
2. ~~Gauges once they have a definition that identifies nobody, for example
   peers currently online.~~ The `peers_online` gauge landed in slice 4.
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

## Slice 4 — the `peers_online` gauge & the update-check smoke test

Run on `fleet/job-mxzkdl0n-dedbb8` on 2026-12-23, fork-local like the previous
slices.

### Follow-up #2: `rustdesk_hbbs_peers_online` (done)

A label-free gauge with the definition of the online-status query: the number
of peers hbbs holds in memory whose `last_reg_time` is younger than
`REG_TIMEOUT` (30 s), the built-in `test_hbbs` peer excluded. It is a count and
nothing else; no peer id, address or key material reaches the exposition.

**Getting the value to the endpoint.** Slice 3 deferred the gauge because the
shared listener renders through a `'static` closure that cannot reach the
`PeerMap`. The closure now reads a process-wide atomic in `src/metrics/mod.rs`
(`metrics::set_peers_online`) that hbbs feeds. `src/metrics_listener.rs`,
`hbbr` and the listener's signature are unchanged.

**Resampled, not tracked.** Three designs were weighed:

| Design | Verdict |
|---|---|
| Count at scrape time | Exact, but the render closure has to own the peer map. It must be `Copy`, so it takes a global handle or a leaked `Box`, plus a lock pass per scrape and a dependency from `metrics` on `peer`. Rejected. |
| Count up on `RegisterPk`, down on timeout | A registration ages out without an event: hbbs never evicts a peer from the map, so the decrement needs a periodic sweep anyway, and the two writers can overwrite each other with a stale count. Rejected. |
| Resample once per second | One task, one writer, covers a registration and a timeout alike. Chosen. |

`sample_peers_online` in `src/rendezvous_server.rs` calls
`PeerMap::count_registered_within(REG_TIMEOUT, SELF_TEST_PEER_ID)` every
second. That method evaluates the same `elapsed < REG_TIMEOUT` expression as
`handle_online_request`, and the timeout stays defined once.

What the cadence costs: the gauge lags a registration or a timeout by at most
one second on a 30-second window, and a peer that is online for less than one
interval between two samples is never seen. The pass takes the peer map's read
lock and, while holding it, each peer's read lock, in the order map → peer. No
code path takes the two the other way round, so the pass cannot deadlock. The
sampler also runs when the endpoint is disabled (`HBBS_METRICS_PORT=0`); its
work is one lock pass per second.

### `DISABLE_UPDATE_CHECK=1` smoke test

Slice 3 covered the knob with a unit test on the parsing only.
`update_check_opt_out_starts_clean` starts the real binary with the knob,
requires the `Update check disabled via DISABLE_UPDATE_CHECK` line in its log
and an answered `RegisterPeer`. It needs no network.

### Plan reflection

- **Adopted:** a stored count instead of a `PeerMap` handle in the render
  closure; `AtomicU64` like every other series in the module instead of the
  suggested `AtomicUsize`; one writer instead of a registration hook plus a
  sweep; `write_counter` generalised to `write_metric(kind)` so the gauge does
  not duplicate the exposition format.
- **Accepted:** the gauge is at most one second stale. The tests wait for a
  sample where the tick's phase is unknown, and the expired-peer check waits
  one interval before it scrapes.
- **Changed after the blind-spot pass:** the existing exact-value tests would
  have gone flaky on the gauge's sampling phase, so each of them waits for the
  gauge before it compares. The SPEC_WALL, environment-variable and acceptance
  tables enumerate the series, so they were updated with the code.

### Verification

| Command | Observed result |
|---|---|
| `cargo test --locked --all-features` (native Linux, cargo 1.95.0) | **101 passed, 0 failed** (98 before the slice): 32 hbbs lib unit, 44 hbbr unit, 25 real-binary integration (3 new: 1 unit, 2 endpoint) |
| The two hbbs metrics integration binaries, repeated 8× | green every time (64 test runs) |
| `cargo clippy --locked --all-features --all-targets` (cargo 1.95.0) | exits 0; 95 findings on `master` and 95 on the branch, none new, compared on a `master` worktree |
| Mutation check: the time condition removed from `count_registered_within` | the read-back peer counts as online and its test goes red; restored byte-identical |
| Zero-leak scan of the slice diff | clean: `127.0.0.1` is the only address, no secrets, no absolute local paths, no private IPs or hostnames, no AI artifacts |

Honest notes:

- `rendezvous_server.rs` is not split, as in slice 1: a split would rewrite the
  upstream hunks this fork keeps intact. It takes 17 lines here, all outside
  those hunks.
- Excluding `test_hbbs` by id is defensive. That peer never registers a key, so
  it never enters the map; the 2.5 s idle assertion shows the gauge stays `0`
  and would also pass without the exclusion.
- A live registration ageing past 30 s is still not exercised, for the gauge as
  for the `offline` outcome. The read-back peer covers the same branch without
  the wait, which the mutation check confirms.
- The other real-binary tests still start hbbs with the update check enabled,
  so each start posts to the RustDesk update API (pre-existing). A follow-up
  can default the test harness to `DISABLE_UPDATE_CHECK=1`. Closed in slice 5.

## Slice 5 — the test harness starts offline & wave wrap-up

Run on `fleet/job-mxzmi7nx-1abe16` on 2026-12-23, fork-local like the previous
slices.

### The harness defaults to `DISABLE_UPDATE_CHECK=1`

`spawn_hbbs` in `tests/common/hbbs.rs` sets `DISABLE_UPDATE_CHECK=1` before a
test's `envs` are applied, so every spawned `hbbs` skips the start-up version
check against the RustDesk update API unless a test passes the variable
itself — the explicit `envs` entry wins over the default, which the slice 4
smoke test, the one call site that names the variable, keeps exercising. No
test needs the check enabled, so no call site changed.

### Wave 6 wrap-up

| Slice | Result |
|---|---|
| 1 | `rustdesk_hbbs_*` counters on a loopback `GET /metrics` (`HBBS_METRICS_PORT` / `HBBS_METRICS_BIND`) plus the real-binary test harness for hbbs |
| 2 | One shared listener transport (`src/metrics_listener.rs`) for hbbs and hbbr; real-binary coverage of the `offline` punch-hole outcome |
| 3 | `DISABLE_UPDATE_CHECK=1|true|yes` opt-out for the start-up and daily version check; `peers_online` gauge deferred |
| 4 | `rustdesk_hbbs_peers_online` gauge (atomic, resampled once per second); update-check smoke test |
| 5 | The test harness starts hbbs offline by default; running the integration suite posts no external requests |

Wave 6 stayed fork-local throughout: nothing was opened, commented or pushed
on `rustdesk/rustdesk-server`, and no slice merged itself to `master`.

### Verification

| Command | Observed result |
|---|---|
| `cargo test --locked --all-features` | **101 passed, 0 failed** (unchanged count: the slice adds no test, it removes one external request per spawned server) |
| Zero-leak scan of the slice diff | clean: no secrets, no absolute local paths, no private IPs or hostnames |
