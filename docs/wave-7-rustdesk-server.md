# Wave 7 — bounded abuse surface, bounded timings, a health surface

Fork-local work on top of the consolidated Wave 6 state. Nothing is merged,
tagged, deployed or published by this wave: the release gate stays closed
until the owner says go.

## Why this wave

The Wave 6 handover left five gaps open (the list at the end of
`docs/wave-6-rustdesk-server.md`). Three of them are product gaps an operator
feels, and this wave closes them:

1. **The abuse surface beyond the pair gate.** The registry of waiting legs
   was unbounded, and the websocket timing knobs accepted any positive
   number of milliseconds.
2. **No application-level health signal.** The shipped container health check
   asked the init system whether the process ran, the Kubernetes example
   probed a TCP port, the systemd units had no watchdog. An operator had no
   way to ask the relay "are you serving?" and get an answer that is about
   the application.
3. **The waiting-leg cap had no operator surface.** The roadmap reserved the
   hook; a reserved hook nobody can read or change is not a feature.

The other two gaps stay open and are listed at the end of this document.

## What landed

| Slice | Result |
|---|---|
| 1 | The waiting-leg cap: `MAX_WAITING_LEGS` (default `0` = unlimited), the park-time gate, the `wait_cap` denial counter, one `warn` per denying state, and the `waitcap` console command |
| 2 | The bounds for the three websocket timing knobs, with the applied values named in the start-up log |
| 3 | The health surface: `GET /healthz` and `GET /readyz` on a listener of its own, on both servers, plus the container health check that probes it |

The contract is `docs/SPEC_WALL.md` §8; the checks are L1–L6, T1–T5 and
H1–H8 in `docs/ACCEPTANCE_TESTS.md`.

### Slice 1 — the waiting-leg cap

A relay leg that arrives without a partner is parked in the waiting registry
until its counterpart shows up or its 30 s waiter deadline passes. Nothing
bounded that registry, so a client that opened legs and never completed a
relay request filled it — the residual risk the Wave 5 spec named as a Tier 3
hook.

- **The cap is global.** The announced client ID is attacker-chosen text, so
  a per-ID cap is bypassed by rotating IDs; the source address is no better,
  because the relay trusts the forwarded headers for the blocklist
  (upstream #634). A global cap bounds the registry and cannot be bypassed.
- **The gate runs at park time**, between the drain gate and the pair-id
  gate, so a refusal during a drain still counts as `drain` and the pair-id
  gate keeps its priority. The count comes from the `PEERS` guard the park
  path already holds: no second lock, and the check and the insert stay in
  one critical section.
- **One warn per denying state, not per pair id.** The per-pair-id
  fingerprint of the quota gate is right for a denial of one id; a flood
  rotates its ids, so the cap denial has its own latch, re-armed when a leg
  parks again.
- **The operator surface is the console**: `waitcap` answers the cap and the
  waiting count, `waitcap <n>` sets the cap live (`0` = unlimited), and an
  invalid argument answers the current state unchanged.

### Slice 2 — the websocket timing bounds

`WS_PING_INTERVAL_MS`, `WS_SILENCE_TIMEOUT_MS` and `WS_HANDSHAKE_TIMEOUT_MS`
accepted any positive number of milliseconds. Two failure modes came with
that: a value of `1` probed every millisecond, and a huge interval raised the
silence deadline with it, which silently switched the half-open cleanup off.

The bounds are `100..=60000` ms for the ping interval and `100..=300000` ms
for the two deadlines. A value outside the range falls back to the documented
default with one `warn` line, exactly like every other knob of this fork, and
the start-up log names the three values in force so a fallback is visible
without reading the warn lines. The ping ceiling is chosen so that twice the
interval stays inside the silence ceiling — the silence deadline can never
leave its own range, and a unit test pins that.

### Slice 3 — the health surface

`GET /healthz` answers `200` + `ok` while the server serves; `GET /readyz`
answers `200` + `ready`, or `503` + `not ready` while hbbr drains. Both
servers answer, on a listener of their own (`HEALTH_PORT`/`HBBS_HEALTH_PORT`,
`HEALTH_BIND`/`HBBS_HEALTH_BIND`), loopback by default, with the same
hardening as the metrics endpoint.

**Why a listener of its own and not a route on the metrics listener.** Two
reasons, both found in review:

- `METRICS_PORT=0` switches the whole listener off. A health endpoint that
  dies with a metrics decision is not a health endpoint.
- The only way to reach a route on the metrics listener from outside the host
  is to widen the metrics bind — and that publishes the unauthenticated
  exposition with it. The health surface publishes two fixed strings and
  nothing else, so it can be opened to a kubelet probe without exposing the
  counters.

The metrics endpoint keeps its own rule: only `GET /metrics` is served there.
The shared transport moved to `src/http_listener.rs`, the metrics surface
stayed in `src/metrics_listener.rs`, and the health surface is a new
`src/health_listener.rs`.

The container health check (`docker/healthcheck.sh`, copied into the image by
`docker/rootfs`) probes the health route in addition to the init-system
check, so the container status reflects the application and not only the
process. A disabled health port is skipped, not failed.

## Plan reflection

The plan was reviewed before the implementation, against four lenses and by
two independent reviewers (one attacking the design, one attacking the
deployment side).

### 🔍 Expert lens

- **The health endpoint does not belong on the metrics listener.** Coupling a
  liveness signal to a metrics decision is wrong, and it forced the metrics
  bind to be widened for a probe. Changed: a dedicated listener.
- **The waiting-leg cap must not be keyed by the announced ID.** That key is
  attacker-chosen text; a per-ID cap is a suggestion, not a bound. Changed:
  a global cap, with the source address rejected for the same reason (the
  forwarded headers are trusted for the blocklist).
- **The cap logic does not belong in `relay_server.rs`.** That file is
  upstream-sized on purpose — the module split waits for the upstream sync —
  so the new logic went into a fork-local module (`src/waiting_legs.rs`) and
  the upstream file keeps three call-site lines.

### 🕳️ Blind-spot scan

| Category | Status | Note |
|---|---|---|
| Error paths | ✅ | An invalid cap or timing value falls back to the default with one warn line; a failed health bind is fail-soft, like the metrics bind. |
| Testing | ✅ | Unit tests for the gate, the knob parsing and the routes; real-binary tests for the park-time refusal, the counter, the console command and both health routes on both servers. |
| Security | ⚠️ | The health surface exposes the drain state; accepted, it is an operational signal and not personal data. The sessions of a client that announces no ID are still unbounded — stated in the spec, not solved here. |
| Performance | ✅ | The cap check reads a length under the guard it already holds; the health listener is idle except for probes. |
| Dependencies | ✅ | No new dependency; the transport is the one the metrics endpoint already uses. |
| State | ✅ | The cap is process-local and resets on restart, like the quota cap and the drain flag. |
| Concurrency | ✅ | The count comes from the held `PEERS` guard, so no second lock is taken and the check and the insert share one critical section. |
| Operational | ⚠️ | A liveness probe on the health port would restart a relay whose auxiliary listener failed to bind; the shipped example keeps the liveness probe on the server's own port. |

### 🌐 3D view

- **[near]** The new code sits in fork-local modules; `relay_server.rs` and
  `rendezvous_server.rs` keep their upstream hunks cherry-pickable.
- **[middle]** The transport is shared by both HTTP surfaces, so the
  hardening rules cannot drift apart.
- **[far]** The deployment surfaces get an application-level signal for the
  first time — the container check, a kubelet probe, a load-balancer probe
  and a monitoring agent can all ask the same question.

### 😈 Devil's advocate

- **The flood is not the waiting registry but the connections that never
  send a relay request.** They never reach the registry, so the cap does not
  count them. Mitigation: the handshake and first-message deadlines bound
  them, and the hole is stated in the spec instead of being papered over.
- **The warn line per denying state hides a growing flood.** Mitigation: the
  refusal is counted in the metrics (`denied_total{reason="wait_cap"}`), so
  the counter — not the log — shows the flood.
- **The timing bounds silently revert an operator's tuned value.** Mitigation:
  the start-up log names the values in force, and the fallback is the
  documented default, which is the behaviour the operator had before the
  knob existed.

### 📋 Result of the reflection

- **Adopted from the review:** a dedicated health listener instead of a
  metrics route; the global cap key; the gate order drain → cap → in_use;
  the count from the already-held guard; a global warn latch instead of the
  per-pair-id one; an operator surface for the cap; the applied timing values
  in the start-up log; the container health check and the Kubernetes example
  as deliverables.
- **Consciously accepted:** the sessions of a client that announces no ID
  stay unbounded (documented, not solved); the readiness state is visible on
  a widened health bind; `relay_server.rs` and `rendezvous_server.rs` stay
  upstream-sized until the upstream sync lands.
- **Plan status:** reworked before the implementation, not afterwards.

## Security assessment of the wave

- **The health surface** answers two fixed strings, carries no counter, no
  address and no identifier, and binds loopback by default. Widening its
  bind publishes the drain state and nothing else. The metrics surface keeps
  its own bind knob and its own rule (`GET /metrics` only).
- **The waiting-leg cap** is an availability guard, not an authentication
  boundary: it limits what an unauthenticated client can occupy. The key is
  global, so it cannot be steered by an announced ID or a forwarded address.
- **The timing bounds** change no protocol and no client behaviour: a ping is
  a standard control frame, and the fallback is the value the operator had
  before the knob existed.
- **No secret, no key material and no personal data** reaches a new surface:
  the health answers are constant, the console reply shows the cap and a
  count, and the metric label `wait_cap` carries no identity.
- **No finding** came out of the two adversarial reviews (design and
  deployment) and the zero-leak scan of the diff.

A visual proof is not applicable: this repository has no UI, and the operator
surface is plain text on a loopback port.

## Verification

See the verification record "Wave 7" at the end of
`docs/ACCEPTANCE_TESTS.md`.

## What stays open

- **The remote operator story.** The metrics and health surfaces are
  loopback-only; the recipe to reach them from outside (SSH tunnel or an
  authenticated reverse proxy) is the top remaining gap.
- **A global cap on the concurrent sessions.** The waiting-leg cap bounds the
  registry; the sessions of a client that announces no ID are not bounded.
  That is a design decision about anonymous clients, not a knob.
- **The instance label.** Several relay processes in one aggregator still
  share one metric name; the reserved `instance` label is unbuilt.
- **The module split** of `relay_server.rs` and `rendezvous_server.rs` stays
  gated behind the upstream sync (#758/#764/#765), together with the tag
  `1.1.17`.
