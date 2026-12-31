# ROADMAP — rustdesk-server (fork of rustdesk/rustdesk-server)

Planning document for this fork on top of the upstream RustDesk server. It
records the benchmark target, the honest product state, the wave history and
the Wave 5 scope. Companion documents: `docs/SPEC_WALL.md` (functional spec),
`docs/ACCEPTANCE_TESTS.md` (observable checks), `DESIGN.md` (output/design
contract), `docs/environment-variables.md` (shipped configuration surface),
`CHANGELOG.md` (what landed).

> Release gate: closed. Nothing is merged, tagged, deployed or published
> without an explicit owner GO. Latest released tag is `1.1.16`; the tree says
> `1.1.17` with everything new under the changelog `Unreleased` section.

---

## 1. Vision & benchmark pin

**Vision:** the operable, self-hosted RustDesk relay: a fork an operator can
run on a public host, observe live, control at runtime, and bound per client —
without RustDesk Server Pro and without guessing with `netstat`.

**Benchmark pins (public, user-visible behaviour only):**

| Benchmark | What it offers | Our differentiation |
|---|---|---|
| rustdesk/rustdesk-server (upstream OSS) | `tb, sb, ls, dt, t, usage` console, block/blacklists, SQLite peer store | the reference we fork from; no live view, no control, no quotas |
| RustDesk Server Pro (managed tier) | web console, per-client billing/throttling, logs, API | we stay loopback-console-first, zero extra services, DB-less relay |
| generic managed relays (hosted plans) | per-key quotas, metrics endpoints, session history, drain/maintenance modes | we ship the same operator capabilities as plain text on loopback ports |

**15-minute OSS substitution test** (re-run each wave; if a stock OSS relay or
a trivial config already delivers 70–80% of the value, stop): upstream OSS
cannot answer "what is relaying right now", "close this one session", "cap
this one client", "give Prometheus something to scrape", "what did this client
do last night", or "drain the relay for maintenance". None of the six answers
exists in stock upstream; each Wave 5 item closes one of them. The fork keeps
its reason to exist.

---

## 2. Honest product state (validated 2026-12-30)

- **What carries:** hbbs/hbbr run upstream-compatible, `cargo test --locked
  --all-features` is green on `master` and on the consolidated branch
  `fleet/job-myaqtb49-f04d3e` (43 hbbs lib unit + 64 hbbr unit + 45
  real-binary integration tests), clippy clean in changed hunks, zero-leak
  gates green.
  The relay has a live view (`sessions`), per-session control (`kill`), a
  per-ID quota, a drain mode, a bounded session history, a persistent audit
  sink and a loopback `GET /metrics` endpoint — the four Wave 5 guardrails
  are implemented and verified, and the stage-4 cross-audit hardened quota
  slot release on pair-id reuse plus pair-id escaping on the console and log
  lines (see `docs/ACCEPTANCE_TESTS.md`). hbbs has the matching
  `rustdesk_hbbs_*` endpoint — registrations, punch-hole and relay requests
  by outcome, online-status lookups and the `peers_online` gauge — served by
  the same listener transport as the relay's. An idle websocket leg is probed
  instead of dropped on both servers (SPEC_WALL §7). Wave 7 adds the
  waiting-leg cap, the bounds for the websocket timings and the health and
  readiness routes on both servers (SPEC_WALL §8).
- **Where it is still short:** the release tag `1.1.17` and the upstream PR
  sync (#758/#764/#765) remain `waiting_go`; the Tier 3 hooks (per-IP quota
  key, a global session cap) are reserved but unbuilt; the remote operator
  story (how an operator reaches the loopback surfaces from outside) is
  still a documented recipe, not a feature.
- **Schieflage (being corrected by this blueprint):** the fork accumulated
  waves of features without a frozen spec wall; `relay_server.rs` and
  `rendezvous_server.rs` remain upstream-sized single modules (~2.2k/~1.7k
  lines) which blocks disjoint parallel slicing. Wave 5 therefore ran as
  ordered serial slices instead of pretending parallelism.
- **Refactor debt:** splitting `relay_server.rs` / `rendezvous_server.rs` is
  deliberately deferred until the upstream PRs (#758/#764/#765) are merged, so
  cherry-picks stay clean. It is a Wave 6 candidate behind the upstream-sync
  gate.

## 3. Wave history (shipped, on `master` unless noted)

- **Wave 1–2:** upstream hygiene fixes (port bounds, registration ordering,
  address validation, frame limits), module split of `common.rs`, changelog +
  release checklist, k8s probes.
- **Wave 3:** forced-relay fix (upstream #677): `ALWAYS_USE_RELAY` no longer
  defeated by the same-intranet shortcut; runtime toggle applies without
  restart; integration tests. PR #1 open.
- **Wave 4:** relay operability: `sessions` (`s`) live view and `kill` (`k`)
  on the hbbr loopback console, with cross-audit hardening. PR #2 open.
  Tag `1.1.17` and upstream PR sync (#758/#764/#765) stay `waiting_go`.
- **Wave 5:** operator guardrails & observability: per-ID quota
  (`MAX_SESSIONS_PER_ID`, console `quota`), drain mode (console `drain`),
  bounded session history (`HISTORY_CAPACITY`, console `history`) and the
  loopback `GET /metrics` endpoint (`METRICS_PORT`/`METRICS_BIND`), with the
  relay end contract (`closed`/`killed`/`error`) and final-byte accounting.
  Implemented as serial slices on the stage-3 branch; the stage-4
  cross-audit fixed quota slot release on pair-id reuse and escaped pair ids
  on the console/log surfaces. Merge, tag and upstream sync stay
  `waiting_go`.
- **Wave 6 slices 1–5:** hbbs observability: the reserved `rustdesk_hbbs_*`
  namespace on a loopback `GET /metrics` endpoint
  (`HBBS_METRICS_PORT`/`HBBS_METRICS_BIND`) — registration, punch-hole and
  relay-request counters by outcome plus online-status lookups, later joined
  by the shared listener transport, the `DISABLE_UPDATE_CHECK` opt-out, the
  `peers_online` gauge and the offline test harness. On `master`
  (`e6f5b2d` … `f85a083`); the upstream hunks (#758/#764/#765) are untouched
  (see `docs/wave-6-rustdesk-server.md`).
- **Wave 6 websocket keepalive:** an idle websocket leg is pinged instead of
  closed by a fixed read deadline (upstream #704), on hbbs and hbbr —
  `WS_PING_INTERVAL_MS`, `WS_SILENCE_TIMEOUT_MS`, `WS_HANDSHAKE_TIMEOUT_MS`;
  SPEC_WALL §7, acceptance checks W1–W9. Built on
  `fleet/job-mxybd7k9-07ec28`, consolidated with the #757 regression test
  (`fleet/job-mxybw9dd-fc7825`) and the #712 frame-survival coverage
  (`fleet/job-mxycs0xy-ec7bc8`) onto `master` `f85a083` on
  `fleet/job-myaau9bv-d69289`; the merge into `master` is pending.
- **Wave 6 audit sink:** persistent audit trail — `AuditSink`
  trait seam + JSONL `FileSink` (`AUDIT_SINK_FILE`, `AUDIT_SINK_REDACT`),
  redacted leg addresses by default, superseded-truth lines for pair-id
  reuse, JSONL contract in `DESIGN.md`, SPEC_WALL §6 amendment, acceptance
  checks A1–A10. Built on `fleet/job-mxx9h96r-ded7b0`, consolidated onto
  `master` `f85a083` on `fleet/job-myaau9bv-d69289`; the merge into
  `master` is pending.
- **Wave 7:** bounded abuse surface and a health surface — the
  waiting-leg cap (`MAX_WAITING_LEGS`, console `waitcap`), the bounds for
  the websocket timing knobs, and the health and readiness routes on a
  listener of their own (`HEALTH_PORT`/`HBBS_HEALTH_PORT`). SPEC_WALL §8,
  acceptance checks L1–L6, T1–T5, H1–H8, handover in
  `docs/wave-7-rustdesk-server.md`. The merge into `master` is pending.

---

## 4. Wave 5 scope — operator guardrails & observability (build wave implemented, stage-4 hardened)

Stage-1 blueprint wave (zero product code), sharpened by the Stage-2
cross-family gap veto (different model family, hostile enterprise lens), then
implemented as the Stage-3 build wave on `fleet/job-mxhfmqxd-cdc1ea`. Four
features, each specified in `docs/SPEC_WALL.md` with observable checks in
`docs/ACCEPTANCE_TESTS.md`; the verification record for the build wave lives
at the end of the acceptance document. Clear A/B separation per the
enterprise-blueprint mandate:

### (A) V1 core scope — concrete and fully testable

1. **Per-ID relay quota.** Concurrent-pair cap keyed by the client ID both
   legs announce in `RequestRelay.id`. Off by default (`MAX_SESSIONS_PER_ID=0`
   preserves upstream behaviour). Rejection closes both legs and counts a
   denial; no protocol change to clients.
2. **Drain mode.** Console toggle `drain <on|off>`, bare `drain` queries.
   While on: no new pairs, no new waiting legs; running sessions keep
   relaying; `sessions`/`kill` keep working. Process-local state; restart
   clears it (documented).
3. **Relay metrics.** `GET /metrics` in Prometheus text format 0.0.4 on a
   dedicated listener, loopback-only by default (port 21120), opt-out via
   `METRICS_PORT=0`, override via `METRICS_BIND` (explicit ops decision).
   Low-cardinality labels only; never per-session identities.
4. **Session history.** Bounded in-memory ring (default 512 entries,
   `HISTORY_CAPACITY` env, `0` disables), surviving `usage` teardown. Console
   `history [n]` and `history clear`.

### (B) Prepared modular extension hooks (reserved, not built now)

- `MAX_SESSIONS_PER_IP` (quota key: source address) and a waiting-leg cap —
  reserved env names, not accepted until implemented. The waiting-leg cap
  shipped in Wave 7 as `MAX_WAITING_LEGS`; the per-IP quota key stays
  reserved, because the relay trusts the forwarded headers (upstream #634)
  and an address key would be spoofable.
- JSONL/file sink for finished sessions with a documented redaction policy —
  built in Wave 6 as the audit sink (`AUDIT_SINK_FILE`, `AUDIT_SINK_REDACT`).
- `rustdesk_hbbs_*` metric namespace — reserved here, built in Wave 6
  slices 1–5 (registrations, punch and relay requests, online-status
  lookups; counters plus the label-free `peers_online` gauge).
- Protocol-level quota rejection message (instead of socket close) once
  coordinated with upstream clients.
- Persistent history (SQLite) — only if a real forensics need appears; the
  relay stays DB-less by upstream design.
- Config-reload hook (SIGHUP or console `reload`) re-reading start-up env
  knobs without a restart.
- History/metrics sink trait so syslog/OTLP/HTTP sinks attach without
  touching relay logic — the `AuditSink` trait exists since the audit sink;
  those further sinks are unbuilt.
- Instance label (`instance`/`relay_id`) reserved so scrapes from several
  relay processes stay distinguishable at the aggregator.
- Health/readiness route on the metrics listener for k8s-style deployments —
  built in Wave 7, but as a listener of its own: a route on the metrics
  listener would die with `METRICS_PORT=0`, and the only way to reach it from
  outside the host is to publish the unauthenticated exposition with it.
- History TTL/redaction policy for in-memory retention beyond the ring cap.
- Denial-log rate limiting beyond the per-pair-id rule (global sampling).
- Quota-key strategy hook (announced ID vs source address vs both).

### Sequencing & slicing

`relay_server.rs` is the shared seam, so the build wave runs **serial ordered
slices** on one worker each (quota → drain → history → metrics), each slice
with its own tests green before the next starts. Splitting the module for
parallel slicing stays gated behind upstream sync (Wave 6 candidate). Test
budget per slice: unit + one real-binary integration test, `cargo test
--locked --all-features` green, clippy clean in changed hunks.

### Non-goals (this wave and beyond, unless re-decided)

- No RustDesk Pro parity features: web console, REST API, user accounts, RBAC.
- No database in hbbr.
- No non-loopback console. The metrics listener is read-only and loopback by
  default; a wider bind is an explicit operator decision.
- No client-protocol changes (the client-facing behaviour of a quota denial
  is "socket closed", same class as today's invalid-key close).
- No release actions: tag, publish, deploy stay behind owner GO.

## 5. Wave 6+ candidates (discovery backlog, not scheduled)

- Module split `relay_server.rs` / `rendezvous_server.rs` — **gated on the
  upstream PRs (#758/#764/#765) landing**, so cherry-picks stay clean.
- Further hbbs gauges — only with a definition that identifies nobody (the
  `rustdesk_hbbs_*` counters, the `peers_online` gauge and the shared
  listener transport shipped as Wave 6 slices 1–5).
- The remote operator story: the metrics and health surfaces are loopback-only;
  the cheapest customer-facing fix is the documented remote-operation recipe
  (SSH tunnel / authenticated read-only reverse proxy).
- A global cap on the concurrent sessions: the waiting-leg cap of Wave 7
  bounds the registry of waiting legs, not the sessions of a client that
  announces no ID.
- The instance label, so several relay processes stay distinguishable in one
  aggregator.
- Upstream-PR follow-ups and tag `1.1.17` release whenever owner GO arrives.
