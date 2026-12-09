# Wave 4 handover — rustdesk-server

Status after the Wave 4 product pass (reverse-grill/EGM review → implementation
→ verification). Target branch is `master`. Nothing was deployed, published or
tagged; the release gate stays closed until the owner decides.

## Feature: hbbr has no live view of relay sessions

An `hbbr` operator had no way to see what the relay is doing right now. The
existing `usage` console command reports only finished sessions (its entries
appear only after the first activity tick and are deleted when a session
ends), so "what is relaying right now, for which pair id, between which
addresses, and how fast" was unanswerable. The only workarounds were external
process inspection or `netstat` guessing — not something an operator of the
loopback console can do on a locked-down host.

The new `sessions` (short `s`) loopback console command answers exactly that:

- one line per **active session**: `<uuid>: <leg a> <-> <leg b>, <secs>s
  <MB>MB <kb/s>kb/s` — pair id, both leg addresses, duration, transferred
  volume and current speed, joined from the existing USAGE map by the
  first-leg address (`session.a`) so traffic numbers stay in one place and no
  counters are duplicated into the relay hot loop;
- one line per **waiting leg**: `<uuid>: waiting from <address>` — an unpaired
  `RequestRelay` leg parked in PEERS (30s waiter expiry still applies);
- empty reply when nothing is relaying or waiting.

Duration starts when the pair forms, not at the first activity tick.

## Internal EGM review (no user questions)

- **Product/benchmark:** the reference product (rustdesk/rustdesk-server
  self-hosted relay) ships console commands `tb, sb, ls, dt, t, usage` — none
  shows active sessions. The 15-minute test: open a remote desktop session
  through the relay, run `printf 'sessions' | nc 127.0.0.1 21117` and expect
  the live pair id with both leg addresses and traffic — before the change the
  answer is empty; after it the session is listed while it runs and leaves the
  view when the legs close.
- **Architecture:** a `SESSIONS` registry (`RwLock<HashMap<uuid, SessionInfo>>`)
  records pair-up and pair-down (insert in `make_pair_`, remove after
  `relay()` returns) and the console command joins it with the existing USAGE
  map instead of duplicating counters into the relay hot loop. Snapshots are
  taken one map at a time: a read guard held across the next lock would queue
  the console behind relay-tick writers (write-preferring tokio RwLock), so
  the console could stall while relay ticks run.
- **Handling/UX:** loopback-only console, same transport operators already use
  (`nc 127.0.0.1 21117`), help text lists `sessions(s)`. No restart needed; the
  view reflects pairing and closing in real time.
- **Security/zero-leak:** the command answers only on the loopback console
  transports: the dedicated console listener binds `127.0.0.1`
  (`src/common/listen.rs`), and loopback connections to the relay port reach
  the console arm only via `relay_server.rs::handle_connection`
  (`!ws && ip.is_loopback()`). It exposes the same address information
  `usage` already exposes to a loopback peer, plus the pair ids those waiting
  legs announced themselves. No new user data is logged. Unit tests use RFC
  5737/3849 documentation addresses; the real-binary integration test binds
  `hbbr` to every interface and connects to the host's non-loopback address,
  because the pairing path refuses loopback sources.
- **QA:** 3 unit tests (help lists the command; the command lists active,
  bare and waiting legs with the joined numbers; an IPv6 session joins its
  usage numbers through the shared `<ip>:<port>` key format). Real-binary
  integration test: parks a websocket leg, pairs a tcp leg, pushes probe and
  64 KiB payloads across a one-second usage window, asserts the session line
  carries both leg addresses and real traffic numbers (MB and kb/s), verifies
  the short form `s`, proves the console responsive at every empty-view
  checkpoint, and proves a non-loopback peer sending `sessions` receives no
  console output. Negative proof: on a fresh relay the short form answers
  empty and `h` lists the command.
- **Deliberate debt:** `src/relay_server.rs` stays a single ~1.2k-line upstream
  module; the code-guard hook blocks on the 500-line governance limit. Same
  rationale as Wave 3 (`rendezvous_server.rs`): splitting an upstream file
  mid-feature buries the change and breaks cherry-picking against upstream PRs
  #758/#764/#765. Tracked as a separate refactor wave.

## What landed

- `src/relay_server.rs`: `SessionInfo`/`SESSIONS` registry (recorded at
  pair-up/pair-down), `WaitingPeer` now carries the waiting leg's source
  address, new `sessions`/`s` console command arm with sequential map
  snapshots, help text lists the command.
- `tests/relay_sessions_console.rs`: real-binary integration test driving the
  full flow (park → pair → traffic → listed with numbers → close → gone).
- 2 unit tests in `src/relay_server.rs` covering help text and the active /
  bare / waiting listing with joined usage numbers.
- `docs/environment-variables.md` (runtime console section) and
  `CHANGELOG.md` document the command.

## Verification evidence

- `cargo test --locked --all-features` (Docker `rust:1-bookworm`; the local
  Windows rustc crashes while linking hbbs): **47 passed, 0 failed** across
  12 suites (37 unit + 10 integration tests), including the 3 `sessions`
  unit tests and the real-binary integration test
  `sessions_console_reports_waiting_and_active_relay_sessions` (~1.5s).
- `cargo clippy --locked --all-features --all-targets`: exits clean; the only
  output is pre-existing upstream noise (manifest warnings for unused
  dependencies `jsonwebtoken`, `machine-uid`, `minreq`, `ping`, and a
  future-incompat note for `nom` v5) — left untouched per editing hygiene.
- Zero-leak review of the full diff: no secrets, no absolute local paths, no
  private IP addresses or hostnames, no AI artifacts. Unit tests use RFC
  5737/3849 documentation addresses; the integration test binds every
  interface and drives a non-loopback peer to prove the console denial.

## Known limitation (cross-test)

Unit tests share the process-global `PEERS`/`SESSIONS`/`USAGE` maps, so
parallel unit tests can observe each other's entries. The new unit tests scope
their assertions to their own entries (and re-check cleanup of exactly their
own ids) instead of asserting a globally empty map. The integration test
spawns a fresh `hbbr` binary and is unaffected.

## Accepted residual risks (Stage-4 cross-audit)

- A client-chosen pair id reused by two concurrent sessions can still
  overwrite the visible entry of the running one (cosmetic in the operator
  view); since the Stage-4 fix, ending one session can no longer delete the
  replacement's line (ownership-checked removal).
- Session and waiting-leg addresses in the view can be influenced via the
  pre-existing X-Real-IP/X-Forwarded-For header trust — the same assumption
  the logs and `usage` already make.
- Any loopback process can reach the console — including a local reverse
  proxy in front of hbbr, whose clients' bytes would be read as console
  commands (pre-existing property of the loopback console transport).

## Go-preparation and remaining gaps

1. **Release tag (owner GO required).** Latest tag is `1.1.16`; `Cargo.toml`
   already says `1.1.17` and everything new is under the `Unreleased`
   changelog section. No tag was created and nothing was published.
2. **Upstream PRs #758 / #764 / #765** are open and mergeable-clean; their
   branches still point at the older commits. Pushing those updates is an
   outward-facing action and needs an owner decision.
3. **Merge candidate:** branch `fleet/job-mxgnitya-98a6bf` → `master`. Nothing
   was merged, tagged, deployed or published by this wave.
4. **Refactor debt:** `relay_server.rs` (and `rendezvous_server.rs` from
   Wave 3) remain single upstream-sized modules; splitting them stays a
   dedicated refactor wave so upstream cherry-picks stay clean.

## Wave 4 stage 5: session kill, zero-leak gate and PR readiness

Stage 5 closed the control gap the `sessions` view exposed: an operator could
see an abusive or stuck relay session but had no way to end it without
restarting `hbbr` or blacklisting the whole client IP. The upstream console
(`tb, sb, ls, dt, t, usage`) still has no per-session control; managed relay
offerings sell exactly that. The new `kill` (`k`) command closes the session
with a given pair id and answers `true`/`false`, so an unknown id is reported
instead of silently ignored.

- An active session is signalled through a `watch` channel carried into the
  relay `select!` loop, so an idle session stops immediately instead of at its
  next traffic or 3s timer tick. A waiting leg is removed from `PEERS`, which
  drops and closes its socket.
- The signal never deletes the registry entry itself; the existing
  ownership-checked teardown removes it, so a reused pair id cannot lose its
  replacement line. A sender clone stays in `make_pair_` for the session's
  lifetime, which keeps the receiver's `changed()` pending even when the map
  entry is replaced.
- The command lives in the same loopback-only console arm as `sessions`; no
  new network surface is opened.

Landed: `src/relay_server.rs` (help text, `kill_session`, cancellation in
`relay()`), `tests/relay_session_kill.rs` (real-binary flow: waiting leg
closed and gone from the view, paired session torn down on both legs, unknown
id answered `false`, console still responsive afterwards), 2 unit tests
(help lists the command; active/waiting/unknown handling), `CHANGELOG.md` and
`docs/environment-variables.md`.

Verification: `cargo test --locked --all-features` — **50 passed, 0 failed**
(39 unit + 11 integration). `cargo clippy --locked --all-features
--all-targets` exits 0; the only findings are pre-existing upstream warnings
outside the changed hunks. Zero-leak gate over the stage diff: no secrets, no
absolute local paths, no private IPs or hostnames, no AI artifacts; tests use
RFC 5737/3849 documentation addresses and resolve a non-loopback source at
runtime.

PR readiness: branch `fleet/job-mxgqk2ky-fff7ba` is the merge candidate toward
`master`, opened as PR #2
(https://github.com/Ralle1976/rustdesk-server/pull/2). Nothing was merged,
tagged, deployed or published; release tag `1.1.17` and the upstream PR
updates (#758/#764/#765) stay `waiting_go`.

Independent cross-family audit (subq-savant-1.4, different model family from
the builder) reviewed the kill path. Verdicts: no lost wakeup for a live
session (the value-carrying `watch` channel survives a send before the relay
loop polls it); no deadlock or lock-order cycle (`SESSIONS` guard ends before
`PEERS`, `PEERS` is dropped before `SESSIONS`/`USAGE` writes); the integration
test proves real socket closure and not just registry removal. Accepted
residual risks:

- **Reused pair id:** `SESSIONS` is keyed by uuid, so a client-chosen id reused
  by a second session overwrites the first entry. The older relay keeps
  running but is no longer reachable through `kill` or visible in `sessions` —
  the same cosmetic limitation accepted in the Stage-4 audit.
- **Blocked writes:** `kill` takes effect at the relay `select!` boundary. A
  leg stuck in a `send_raw` (or a throttled limiter) can take up to its 30s
  write timeout to close; an unblocked session stops immediately.
- **Pairing window:** a kill that lands between “waiting leg removed” and
  “`SESSIONS` entry inserted” answers `false` and the pair completes. The
  window is microseconds; the operator retries.
- **Waiting-leg target:** `kill` removes the currently registered leg for that
  id (no generation check, unlike the 30s expiry timer), because the operator
  acts on the current view. A replacement leg with a recycled id is therefore
  the one the command closes.

## Post-wave discovery gaps (customer & competition view, for Wave 5)

1. **No per-key or per-session quota.** `TOTAL_BANDWIDTH` is a process-wide
   cap and pair count is unbounded, so one client can exhaust the relay for
   everyone. Managed relays bill and throttle per key; a max-concurrent-pairs
   guard and per-key accounting are missing core functions.
2. **No metrics endpoint.** Operators must poll the loopback console; there is
   no Prometheus/OpenMetrics surface for session count, throughput or denials,
   which hosted competitors expose by default.
3. **No session history.** `usage` numbers vanish when a session ends, so
   abuse forensics and capacity planning have no audit trail beyond logs.
4. **No drain mode.** `kill` covers one pair id; a maintenance drain (stop
   accepting new pairs, list who is still active, close them deliberately)
   is still manual.
5. **Refactor debt:** split `relay_server.rs` / `rendezvous_server.rs` after
   the upstream PRs land, so cherry-picks stay clean.
