# SPEC WALL — rustdesk-server Wave 5 (spec freeze, zero product code)

Functional specification for the Wave 5 operator guardrails: per-ID quota,
drain mode, relay metrics and session history. Written before any product
code changes; the build wave implements against this document and
`docs/ACCEPTANCE_TESTS.md`. Console conventions and output rules live in
`DESIGN.md`.

Grounding facts from the current tree (verified 2026-12-10, `src/relay_server.rs`):

- A relay leg announces itself with `RequestRelay { id, uuid, licence_key, … }`
  (`libs/hbb_common/protos/rendezvous.proto`): `id` is the client's RustDesk
  ID, `uuid` is the client-chosen pair id.
- `PEERS` (waiting legs, 30s expiry), `USAGE` (per-`<ip>:<port>` traffic, wiped
  at teardown) and `SESSIONS` (active pairs keyed by pair id, recorded at
  pair-up in `make_pair_`, removed after `relay()` returns) are the existing
  registries. `WaitingPeer` currently stores generation, address and stream —
  **not** the announced client ID.
- The loopback console dispatches `h, tb, sb, ls, dt, t, usage(u),
  sessions(s), kill(k), blacklist(b), blocklist(B), ba/br, Ba/Br` with the
  convention "bare command queries, argument sets"; setter paths and
  unparseable arguments are currently **silent** (`tb abc` and `tb 512`
  produce no console output), so the definite-answer convention specified
  below is a fork addition, not upstream parity.
- No HTTP framework is in active use by the binaries (`axum` is declared but
  unused), so the metrics transport must not pull in a framework.

---

## 1. Produktleiter: benchmark & substitution view

Managed relay offerings sell exactly these four capabilities; upstream OSS has
none of them. The 15-minute tests below are written from the operator's seat
(loopback console + a scraper), each must fail before its feature exists and
pass after:

| Question an operator asks | Today (upstream + fork) | After Wave 5 |
|---|---|---|
| "Cap this one client before it eats my relay." | only process-wide `TOTAL_BANDWIDTH`; manual IP blocklist after the damage | `MAX_SESSIONS_PER_ID` guard, denial counted and visible |
| "Patch the relay without cutting live sessions." | `kill` per pair id, one at a time; new pairs keep arriving during the window | `drain on` → finish live sessions in peace, flip back |
| "Feed my monitoring." | poll the console with `nc` and parse prose | `GET /metrics` scrape, text format 0.0.4, loopback default |
| "What did that client do last night?" | `usage` rows vanish at teardown; only `info` logs | `history` keeps the last N finished sessions with traffic |

None of these is replaceable by a stock config tweak or a wrapper script
without re-implementing the feature — substitution check passes.

**Tier classification (operator value):**

- **Tier 1** — must-have for the "operable relay" goal: per-ID quota, drain
  mode, metrics endpoint.
- **Tier 2** — high value, bounded scope: in-memory session history.
- **Tier 3** — reserved hooks, not built this wave: per-IP quota key,
  waiting-leg cap, history file sink, hbbs metrics, protocol-level rejection
  message, persistent history.

---

## 2. Architekt: data model & integration points

All state stays in `hbbr` (`src/relay_server.rs`) unless noted. New globals
follow the existing `lazy_static` + atomics pattern; nothing persists to disk.

### 2.1 New state

| Item | Type | Purpose |
|---|---|---|
| `MAX_SESSIONS_PER_ID` | `AtomicUsize` (pairs), init from env `MAX_SESSIONS_PER_ID` | concurrent-pair cap per client ID; `0` = unlimited (default) |
| `ACTIVE_PER_ID` | `RwLock<HashMap<String, usize>>` | live pair count per announced client ID, maintained at pair-up/pair-down |
| `DRAINING` | `AtomicBool` | drain mode flag |
| `HISTORY` | `RwLock<VecDeque<HistoryEntry>>` (capacity-capped ring) | finished-session audit ring |
| `HISTORY_CAPACITY` | `AtomicUsize`, init from env `HISTORY_CAPACITY` | ring cap, `0` disables recording |
| `SESSIONS_TOTAL`, `SESSIONS_DENIED_TOTAL`, `BYTES_TOTAL` | `AtomicU64` | lifetime counters for metrics |
| `METRICS_PORT` / `METRICS_BIND` | start-up config, init from env | metrics listener; default `21120` on `127.0.0.1`, `0` disables |

`WaitingPeer` gains the announced client ID so pair-up knows both legs' IDs
(the second leg's ID arrives in its own `RequestRelay` at pair time). The
session record stores **both** announced IDs at pair-up so pair-down
decrements exactly what pair-up incremented. The registry removal stays
ownership-checked (the pair-id gate below keeps a live id from being
re-paired; the check is defense in depth).

**Env parsing contract:** the new knobs are parsed once at start-up; invalid
or out-of-range values (`MAX_SESSIONS_PER_ID`, `HISTORY_CAPACITY` outside
`0..=65535`, non-numeric `METRICS_PORT`, unparseable `METRICS_BIND`) fall
back to the documented default with one `warn` line. `METRICS_PORT=0`
disables the metrics listener regardless of `METRICS_BIND`.

### 2.2 Pair-up flow (drain + quota + counters)

**Quota-key normalization.** Each announced ID (`RequestRelay.id` of either
leg) used as a quota key must be at most 512 bytes. An over-bound ID
refuses the pair at the gate (counted denial, reason `quota`). An empty
announced ID is no identity at all, not an abusive one: the first-party
controlled leg announces none (upstream sends `RequestRelay { licence_key,
uuid, ..Default::default() }`), so it is no quota key — it neither counts
nor refuses the pair. IDs are never truncated and never routed to a sentinel
bucket — truncation collides distinct clients, a sentinel bucket is a quota
bypass. The ID stays an opaque bounded string: never parsed, never trusted.

**Park-time pair-id gate.** A live session owns its pair id until it ends.
When a leg arrives and finds no waiting peer (the park path), the gate checks
`SESSIONS` before parking: if a session is registered under the announced
pair id, the leg's socket closes immediately as one counted denial (reason
`in_use`), warned once per pair id. Before the gate a second pair could
replace the registry entry of a running session, which then vanished from
`sessions`, survived `kill` and never reached `history`. The first-party
client draws a fresh UUID v4 for every relay attempt on the controlling side
(the controlled side only echoes it), so only a reuse the server cannot tell
from an accident is refused; the id is free again once its session ended.

**Park-time drain gate.** When a leg arrives and finds no waiting peer (the
park path), the drain gate runs *before* parking: if `DRAINING`, the leg's
socket closes immediately as one counted denial (reason `drain`). Drain
means "no new waiting legs", not just "no new pairs"; a leg parked before
drain started is not paired and expires via the existing 30s waiter path.

**Pair-up gate — one atomic critical section.** When the second leg finds a
parked peer, gate and accounting run under a single write lock, so a
concurrent pair-up announcing the same ID cannot slip between check and
increment. The parked leg is removed from `PEERS` first (as today); a
rejected pair therefore destroys the parked leg's socket — intended, both
legs are closed. The `PEERS` guard is held from that removal until the new
session is registered in `SESSIONS`, so the park-time checks and the
registration see the same `PEERS` state: no leg parks for a pair id between
its pair-up and its registration. Lock order: no path takes `PEERS` while
holding another registry lock; the pair and park paths hold `PEERS` and take
the other locks in that order.

1. Drain gate: if `DRAINING`, close both legs, log one `warn` line, increment
   the denial counter (reason `drain`), do not record history.
2. Quota gate: join both announced IDs (normalized per above); for each
   distinct ID, if `MAX_SESSIONS_PER_ID > 0` and `ACTIVE_PER_ID[id] >= cap`,
   close both legs, log one `warn` line, increment the denial counter
   (reason `quota`), do not record history. An over-bound ID refuses the pair
   here; an empty announced ID is skipped — it is no key.
3. Admission: existing pair-up continues unchanged, plus
   `ACTIVE_PER_ID[id] += 1` for each distinct announced ID that is not empty
   and `SESSIONS_TOTAL += 1`.

**Relay end contract.** The single teardown path after `relay()` returns owns
all pair-down accounting, inside the existing ownership-checked `SESSIONS`
removal (the park-time pair-id gate keeps a live id from being re-paired,
so the check is defense in depth: a reused id must not corrupt another session's
counts — decrement only the stored pair's own IDs, append history only when
the ownership check passes). `relay()` must propagate its **final** transfer
total and elapsed time to that teardown: today the loop writes `USAGE` only
on ≥1s ticks and a `break` skips the tick, so sessions shorter than one tick
record no usage at all and every longer session loses its tail bytes —
history and `bytes_total` built from the last `USAGE` row would undercount
by construction. `relay()` must also return a **structured end reason**:

| End reason | Meaning | Loop exit today |
|---|---|---|
| `killed` | operator-initiated end | console `kill` cancel; blocklist cut |
| `error` | transport failure | any `Err` (idle timeout, send failure/timeout) **and** leg receive errors — today a recv error and a clean close are indistinguishable (`Ok(())` both); the contract requires classifying them |
| `closed` | clean close by either leg | both recv sides returned `None` |

**Rejected alternative:** enforcing the quota gate at park time — impossible
correctly, because the waiting leg does not know its future peer's ID (the
drain gate is at park time; the quota gate stays at pair-up). The park-time
flood exposure (unlimited 30s-bounded waiting legs per ID) stays a known
residual risk; the waiting-leg cap is a Tier 3 hook.

**Rejected alternative:** a protobuf-level denial message — a client-protocol
change that needs upstream coordination; the (B) hook keeps the door open.

### 2.3 Console commands (loopback, existing conventions)

| Command | Behaviour |
|---|---|
| `quota` / `q` | reply: configured cap + top 20 IDs by active pairs (`<id>: <n>` lines) |
| `quota <n>` / `q <n>` | set cap live, range `0..=65535`; `0` disables; reply mirrors the bare `quota` reply. Lowering the cap below live usage never terminates sessions — the cap gates new pair-ups only; the ranking keeps listing over-cap IDs so the operator sees the tension |
| `drain` / `d` | reply: `DRAINING: on` / `DRAINING: off` |
| `drain on` / `drain off` | flip the flag; reply mirrors the bare `drain` reply |
| `history [n]` / `hy [n]` | last `n` (default 20) finished sessions, newest first, one line each: pair id, both leg addresses, both announced IDs, duration, transferred MB, end reason; an announced ID the client did not send reads as `-` |
| `history clear` | wipe the ring; reply `cleared` |
| help (`h`) | lists every new command, long and short forms per existing style |
| `kill` / `k` without a pair id | reply: `usage: kill <uuid>` |
| any other token | reply: `unknown command: <token>` on both consoles, so a typo is never read as an empty view; a connection that sends nothing, or whitespace only, gets no reply |

**Argument parsing (explicit fork convention):** the three new commands
always answer — bare query, valid setter, *and* invalid argument answer the
current state. This deliberately deviates from the current upstream console,
where setters and unparseable arguments are silent (`tb abc` produces no
output); it matches the fork's Wave 4 commands (`sessions`, `kill`), which
already answer definitely. `history` checks the literal subcommand `clear`
first, then parses the argument as a row count; any other value (non-numeric,
out of range) answers the bare-query output, never an error envelope.
`drain` accepts only `on`/`off` as setters.

**Live traffic numbers:** the `sessions` and `usage` traffic columns are
written by the relay loop's accounting tick, which runs every second. The
tick is the only loop pass a quiet session gets, so a longer period left a
burst followed by silence at `0.00MB` until the next one.

Out of scope for the console: setting `HISTORY_CAPACITY` or the metrics
listener at runtime (start-up config only in V1).

### 2.4 Metrics endpoint

- Dedicated `TcpListener`, default `127.0.0.1:21120`; `METRICS_PORT=0`
  disables (and wins over `METRICS_BIND`); `METRICS_BIND` overrides the bind
  address (documented as an explicit operator decision — the endpoint is
  read-only but exposes counters; docs must say "put a reverse proxy with
  auth in front").
- Bind failure is fail-soft: one `warn` line, the relay keeps serving, the
  metrics endpoint stays down (an auxiliary surface must not take the relay
  down; the warn makes the outage visible).
- Minimal hand-rolled HTTP with listener hardening: one request per
  connection, then close (`Connection: close`); read deadline 10s; request
  line + headers capped at 2 KiB (overflow closes the connection); at most
  8 concurrent connections (excess closed immediately); only `GET /metrics`
  gets `200 OK` with `Content-Type: text/plain; version=0.0.4`; every other
  request path/method gets `404` and close. No request body parsing.
- Exposition correctness (text format 0.0.4): every line LF-terminated and
  the last byte of the body is LF; label values escaped (`\`, `"` and
  newline); declaration order = exposition order; no timestamps.
- Exposed metrics (all `rustdesk_relay_*`, HELP/TYPE lines mandatory):

| Metric | Type | Meaning |
|---|---|---|
| `rustdesk_relay_sessions_active` | gauge | `SESSIONS` length |
| `rustdesk_relay_sessions_waiting` | gauge | `PEERS` length |
| `rustdesk_relay_sessions_total` | counter | lifetime pair-ups |
| `rustdesk_relay_sessions_denied_total` | counter | gate denials, split by a `reason` label (`quota`, `drain`, `in_use`, `wait_cap`) |
| `rustdesk_relay_bytes_total` | counter | lifetime relayed bytes; fed from relay-task totals (per-tick deltas plus the final task total — `USAGE` rows are cumulative per session and must not be re-added wholesale) |
| `rustdesk_relay_history_entries` | gauge | ring length |
| `rustdesk_relay_drain_active` | gauge | `1` while draining |
| `rustdesk_build_info{version="…"}` | gauge | constant `1`, labels: version only |

**Label discipline:** no client IDs, no pair ids, no IP addresses — labels
stay low-cardinality and non-identifying. `reason` is the only non-`version`
label allowed: four fixed values, non-identifying. If a future slice needs
richer dimensions, it must re-pass this rule.

### 2.4b hbbs metrics endpoint (Wave 6 slice 1)

The rendezvous server gets an endpoint of the same shape as §2.4 on its own
listener; every transport rule above applies unchanged (one request per
connection, 2 KiB head cap, 10s read deadline, at most 8 concurrent
connections, `GET /metrics` only).

- Dedicated `TcpListener`, default `127.0.0.1:21121`; `HBBS_METRICS_PORT=0`
  disables (and wins over `HBBS_METRICS_BIND`); `HBBS_METRICS_BIND` overrides
  the bind address. An unparseable or out-of-range value falls back to the
  default with one `warn` line.
- Bind failure is fail-soft: one `warn` line, hbbs keeps serving, the endpoint
  stays down.
- Exposed metrics (all `rustdesk_hbbs_*`, HELP/TYPE lines mandatory):

| Metric | Type | Counted when |
|---|---|---|
| `rustdesk_hbbs_register_peer_total` | counter | a `RegisterPeer` with a valid id arrives over UDP; the built-in keep-alive registration (once per second) is excluded |
| `rustdesk_hbbs_register_pk_total` | counter | a `RegisterPk` arrives over UDP or over TCP (TCP is answered `NOT_SUPPORT`, still a request received) |
| `rustdesk_hbbs_punch_requests_total` | counter | a `PunchHoleRequest` is answered; `result` is the reply hbbs sends: `punch`, `fetch_local_addr`, `id_not_exist`, `offline`, `license_mismatch` |
| `rustdesk_hbbs_relay_requests_total` | counter | a `RequestRelay` arrives; `result` is `forwarded` (passed on to the registered peer), `not_found` or `invalid_uuid` |
| `rustdesk_hbbs_online_requests_total` | counter | an `OnlineRequest` is answered on the NAT test port; once per request, however many peers it asks about |
| `rustdesk_hbbs_peers_online` | gauge | the number of peers hbbs holds in memory whose last registration is younger than the registration timeout (30 s), which is what the online-status query reports as online; the built-in keep-alive peer is excluded; resampled once per second; no labels |
| `rustdesk_build_info{version="…"}` | gauge | constant `1`, labels: version only |

**Label discipline (re-passed for this slice):** §2.4 allows no label but
`version` and `reason`. This slice adds one more outcome label, `result`, on
two families, with a closed vocabulary of eight values. It carries no peer
id, address or key material. `LICENSE_OVERUSE` is defined by the protocol but
never sent by hbbs, so it has no series. Any further label re-passes this
rule.

**Scope decisions:** counters plus one label-free gauge. The peer map has no
size bound, so per-peer series would be a cardinality hole; the gauge that
followed, `rustdesk_hbbs_peers_online` (Wave 6 slice 4), is a bare count that
identifies nobody. The listener rules stay outside `src/common/` and outside
the upstream hunks (#758/#764/#765), so cherry-picks stay clean; since slice 2
hbbs and hbbr share them, and since Wave 7 added a second surface, the shared
transport lives in `src/http_listener.rs` and the surfaces in
`src/metrics_listener.rs` and `src/health_listener.rs`.

### 2.5 Tier map

| Feature | Tier | Rationale |
|---|---|---|
| Per-ID quota | 1 | closes the last unbounded-resource hole |
| Drain mode | 1 | completes the W4 operate loop (see → act → wind down) |
| Metrics endpoint | 1 | hosted competitors expose metrics by default |
| Session history | 2 | forensics value with bounded, memory-only scope |
| Hooks (§B) | 3 | reserved names only, no behaviour |

---

## 3. Security, privacy & zero-leak (zero-code threat model)

**Trust boundaries:**

1. **Loopback operator** — any local process can send console commands and
   scrape metrics (pre-existing property of the loopback transports). New
   commands add no new transport; `kill`, `drain`, `history` inherit the same
   boundary. `history` exposes exactly what `sessions`/`usage` already expose
   to loopback, plus announced IDs — same trust domain.
2. **Relay clients (untrusted)** — can announce arbitrary `id` strings and
   pair ids. The quota key is therefore attacker-chosen text: treated as an
   opaque bounded string (cap stored ID length; drop IDs beyond a sane bound,
   e.g. 512 bytes, before using them as keys), never parsed, never trusted.
   Key-insight: a hostile client cannot exhaust another ID's slots unless it
   announces that ID — the same spoofing surface the relay protocol already
   has (the announced ID is used for addressing today). Quota is an
   availability guard, not an authentication boundary.
3. **Scraper** — `GET /metrics` is read-only, default loopback, no labels with
   identities; a wider `METRICS_BIND` is the operator's decision and the docs
   must say "put a reverse proxy with auth in front".
4. **Probe** — the health surface (`/healthz`, `/readyz`) answers two fixed
   strings, no counters, no addresses, no identifiers. A wider health bind
   therefore publishes nothing an operator would have to hide; the readiness
   state (draining or not) is an operational signal, not personal data.

**Rollenmatrix (OSS single-role reality):**

| Role | Console | Metrics | Quota/drain control |
|---|---|---|---|
| Local operator (loopback) | full | read | yes |
| Remote scraper (via METRICS_BIND) | none | read-only | none |
| Relay client | none | none | none |

RBAC/user roles do not exist in the OSS server (single-operator model); a
Pro-style RBAC layer is out of scope. Mandanten-isolation = the pair id +
leg socket isolation upstream provides; quota does not change it.

**Invariants:**

- No new non-loopback listener by default; metrics listener is the only new
  network surface and defaults to `127.0.0.1`.
- Metrics/historical data never contains secrets or key material.
- Drain and quota state are process-local; no remote settable state.
- History ring is memory-bounded; `0` disables; teardown on every path (see
  acceptance tests) so entries cannot leak.
- Zero-leak gate applies to docs and tests: no secrets, no absolute local
  paths, no private IPs/hostnames, no AI artifacts; tests use RFC 5737/3849
  documentation addresses.

**Accepted residual risks (documented, not fixed by Wave 5):**

- **Waiting-leg flood:** Wave 7 bounds the registry of waiting legs
  (`MAX_WAITING_LEGS`, §8.1), so the flood is no longer unbounded. Two holes
  stay open and are stated, not solved: a leg that never sends a valid relay
  request never reaches the registry (the handshake and first-message
  deadlines bound those connections), and the concurrent sessions of a client
  that announces no ID are not counted by the cap — an announced-ID-less
  client is no quota key by §2.2's decision.
- **Targeted quota denial via announced-ID spoofing (new with quota, accepted
  for V1):** an attacker controlling both legs announces a victim's ID and
  occupies its slots — the guard becomes a targeted denial lever against
  that ID. Accepted because the cap defaults off, the attack is targeted
  rather than mass-scale, and the operator levers (`blocklist`, `kill`, cap
  tuning) remain; the Tier 3 quota-key-strategy hook (e.g. source-address
  pinning) is the later mitigation. The same argument is why the waiting-leg
  cap of §8.1 is global and not keyed by the announced ID.
- The pre-existing X-Real-IP/X-Forwarded-For trust on the WebSocket port
  (upstream issue #634) — quota keys are IDs, not IPs, so it does not add a
  new bypass.
- **History retention & privacy:** entries carry both leg addresses (IPs are
  personal data) and announced IDs. Retention is process-lifetime, bounded
  by the ring cap; erasure = capacity eviction, `history clear`, process
  restart. Never persisted; a TTL policy is a (B) hook, and redirecting
  history to disk requires the file-sink redaction policy first.
- **Denial-log amplification:** each denial feeds one warn line and a
  counter — rate-limited by contract to one warn per pair id while the
  denying state (drain on / cap full for that ID) persists, so a client
  retry storm cannot spam the log or amplify CPU via logging.

---

## 4. UX/Handling (operator ergonomics)

Headless product: the console, the metric exposition and the log lines are
the UX. Contract in `DESIGN.md`; the essentials:

- Every new command follows the existing "bare = query, argument = set"
  convention, with a short alias, and appears in `h` help.
- Replies are plain ASCII, stable column order, parseable line formats; the
  `history` line is a strict superset of the `sessions` line format so an
  operator learns one shape.
- Failure answers are definite: `drain` answers its state even when the flag
  did not change (invalid argument), `kill` already answers `false` for an
  unknown id — quota set with an out-of-range value answers the current value
  unchanged, mirroring `tb`.
- Log discipline: exactly one `warn` line per denial (no per-leg spam); one
  `info` line at pair-up/teardown as today.

---

## 5. QA view

Build-wave slicing: the four features land as serial slices in the order
quota → drain → history → metrics (shared seam in `relay_server.rs`), each
slice appending its verification record to `docs/ACCEPTANCE_TESTS.md` before
the next starts.

Every feature ships with unit tests (registry/console logic, in-module) and
one real-binary integration test (loopback console + sockets, per the
existing test style in `tests/`). The deterministic checks live in
`docs/ACCEPTANCE_TESTS.md`; the build wave runs `cargo test --locked
--all-features` and `cargo clippy --locked --all-features --all-targets` with
findings only outside changed hunks accepted. Maturity in the fleet roadmap
only moves when that evidence exists.

The Wave 6 hbbs metrics slice follows the same gates; its checks (HM1–HM13)
and its verification record are appended to `docs/ACCEPTANCE_TESTS.md`.

---

## 6. Wave 6 amendment — the audit sink un-freezes disk persistence

The §3 statement "never persisted" was the Wave 5 state, not a law for every
future wave: the handover's Wave 6 gap list names the persistent audit trail
"the first real customer pull". This amendment replaces the §3 line above:

- **Sink seam (the reserved hook):** `AuditSink { fn record(&AuditRecord) }`
  in `src/audit_sink.rs`; V1 ships the JSONL `FileSink`. Later sinks (SQLite,
  syslog, structured logging) implement the same trait.
- **Redaction policy (the §3 gate):** leg addresses are personal data and
  default to `<redacted>`; `AUDIT_SINK_REDACT=off` is the operator's explicit
  opt-out. Announced IDs stay in clear text — they are the operational
  identity the loopback console and `history` already show, and a hashed ID
  would break the cross-surface correlation an operator needs for forensics.
  The trade-off is documented: the file carries device identifiers, so it is
  personal data with an operator-owned retention policy (erasure = delete
  the file; `history clear` touches only the ring; built-in TTL/rotation
  stays a reserved hook).
- **Truthfulness:** the park-time pair-id gate (§2.2) keeps a live pair id
  from being re-paired, so a finished session always reaches the ring and
  the file. The teardown stays ownership-checked as defense in depth: a
  teardown that still finds a foreign entry under its id writes an audit
  line with `superseded: true` and the ring skips that entry. A persistent
  trail must not be selectively erasable, whatever race a future change
  introduces.
- **Knobs:** `AUDIT_SINK_FILE` (path doubles as the on/off switch; unset
  keeps the relay memory-only = upstream behaviour), `AUDIT_SINK_REDACT`
  (`on`/`off`, invalid → `on` + one warn; set-without-file warns). Created
  files get owner-only permissions (0600, unix). One file per relay
  instance; rotation = external move/delete, the next record recreates it.
- **Field list:** `ts` (Unix seconds), `uuid`, `a`, `b`, `id_a`, `id_b`,
  `duration_secs`, `bytes` (= `total_bits / 8`, the same conversion the
  metrics counter and the console history line use), `reason`, `superseded`.

---

## 7. WebSocket liveness (Wave 6)

Upstream closed every post-handshake websocket leg with a fixed 30 s read
deadline, so an idle but alive client reconnected in a loop
(rustdesk/rustdesk-server#704). The contract:

- **Pre-handshake stays strict.** A connection that does not complete the
  upgrade within `WS_HANDSHAKE_TIMEOUT_MS` (default 30000) is closed, and a
  request that is not an upgrade is refused. The slowloris guard in front of
  the handshake is unchanged.
- **A quiet leg is probed, not dropped.** Every `WS_PING_INTERVAL_MS`
  (default 15000) without an inbound frame, hbbs and hbbr send a ping on the
  websocket leg. Any inbound frame, a pong included, proves liveness.
- **A silent leg is dropped.** A leg that sends nothing at all for
  `WS_SILENCE_TIMEOUT_MS` (default 30000) is closed, so half-open connections
  do not pile up. A value below twice the ping interval is raised to it;
  twice the interval saturates instead of wrapping.
- **Raw TCP legs are unchanged.** They keep their read deadlines, and a relay
  session still ends after 30 s without traffic on either leg.
- **Control frames are not requests.** On hbbr, a control frame that arrives
  before the relay request keeps the leg waiting; it used to parse as an
  empty request and drop the leg.
- **Knob discipline.** The three values are read once at start-up. A
  positive integer is taken as milliseconds; zero, unparseable and
  out-of-range text falls back to the documented default with one `warn`
  line. No client-protocol change: a ping is a standard websocket control
  frame.
- **Not covered.** An hbbs leg whose sink moved to the punch-hole flow can no
  longer be pinged and keeps the plain read deadline.

The checks are W1–W9 in `docs/ACCEPTANCE_TESTS.md`.

---

## 8. Wave 7 — bounded abuse surface, bounded timings, a health surface

Wave 7 closes three open gaps of the Wave 6 handover: the abuse surface
beyond the pair gate, the unbounded websocket timings, and the missing
application-level health signal. All three are operator-facing and ship with
their own checks.

### 8.1 The waiting-leg cap

A relay leg that arrives without a partner is parked in the waiting registry
until its counterpart shows up or its 30 s waiter deadline passes. Nothing
bounded that registry: a client that opened legs and never completed a relay
request filled it.

- **The cap is global, not per announced client ID.** The announced ID is
  attacker-chosen text, so a per-ID cap is bypassed by rotating IDs; the same
  argument rules out the source address, because the relay trusts the
  forwarded headers for the blocklist (upstream #634), so an address is
  spoofable too. A global cap bounds the registry itself and cannot be
  bypassed.
- **The gate runs at park time**, between the drain gate and the pair-id gate:
  a refusal during a drain counts as `drain` (§2.2), and a leg that names the
  pair id of a live session is still refused as `in_use`. The count comes from
  the `PEERS` guard the park path already holds, so no second lock is taken
  and the check and the insert stay in one critical section.
- **A refused leg is closed at once** and counted as
  `rustdesk_relay_sessions_denied_total{reason="wait_cap"}`.
- **One warn line per denying state, not per pair id.** The per-pair-id
  fingerprint of §3 is right for a quota denial of one id; a flood rotates its
  ids, so the cap denial has its own latch that is re-armed when a leg parks
  again. A flood therefore stays one log line and one counter.
- **The operator surface is the console.** `waitcap` answers the cap and the
  legs waiting under it; `waitcap <n>` sets the cap live (`0..=65535`, `0` =
  unlimited) and answers the same state. An invalid argument answers the
  current state unchanged (§2.3). The start-up knob `MAX_WAITING_LEGS` sets
  the same value; `0` keeps the upstream behaviour.
- **What the cap does not bound** (stated, not solved): a leg that never
  sends a valid relay request never reaches the registry, and the concurrent
  sessions of a client that announces no ID are not counted here — the
  announced-ID-less client is no quota key by §2.2's decision. A global
  session cap is a later hook.

### 8.2 Bounds for the websocket timings

The three timing knobs of §7 accepted any positive number of milliseconds:
`WS_PING_INTERVAL_MS=1` probed every millisecond, and a huge interval raised
the silence deadline with it, which silently switched the half-open cleanup
off.

- **Accepted ranges** (milliseconds, inclusive): `WS_PING_INTERVAL_MS`
  `100..=60000`, `WS_SILENCE_TIMEOUT_MS` and `WS_HANDSHAKE_TIMEOUT_MS`
  `100..=300000`.
- **A value outside the range is not a value**: it falls back to the
  documented default with one `warn` line, exactly like every other knob of
  this fork. The start-up log names the three values in force, so a value
  that fell back is visible there too.
- **The invariant**: the silence deadline is raised to twice the ping
  interval, so the ping ceiling must stay below the silence ceiling
  (`60000 * 2 <= 300000`). A unit test pins it, so a later change that breaks
  it fails instead of silently pushing the silence deadline out of range.
- **The floor is deliberately low** (`100` ms): it rules out the millisecond
  values that turn every leg into a ping generator, and it keeps the
  keepalive checks runnable in seconds.

### 8.3 The health surface

Until now no shipped deployment surface had an application-level health
signal: the container healthcheck asked the init system whether the process
ran, the Kubernetes example probed a TCP port, the systemd units had no
watchdog. Wave 7 adds a surface both servers answer.

- **A listener of its own**, not a route on the metrics listener. Two reasons:
  `METRICS_PORT=0` would take the health routes with it, and the only way to
  reach a route on the metrics listener from outside the host is to widen the
  metrics bind — which publishes the unauthenticated exposition with it. The
  health surface publishes two fixed strings and nothing else.
- **Routes.** `GET /healthz` → `200` + `ok` while the process serves;
  `GET /readyz` → `200` + `ready`, or `503` + `not ready` while `hbbr`
  drains. Every other method or path → `404`, exactly as on the metrics
  surface.
- **The same transport rules** as the metrics endpoint: one request per
  connection, 2 KiB request head, 10 s read deadline, at most 8 concurrent
  connections, fail-soft bind, loopback by default. The metrics endpoint
  keeps its own rule: only `GET /metrics` is served there.
- **Knobs.** `HEALTH_PORT` (`21122`) / `HEALTH_BIND` for `hbbr`,
  `HBBS_HEALTH_PORT` (`21123`) / `HBBS_HEALTH_BIND` for `hbbs`. Port `0`
  disables the surface and wins over the bind address; an invalid value
  falls back to the documented default with one `warn` line.
- **The readiness state is a process-global** (the Wave 6 slice-4 pattern):
  the relay clears it when the drain mode goes on and sets it when it goes
  off. `hbbs` has no drain mode and is always ready.
- **The shared-pod caveat is part of the contract**: `hbbs` and `hbbr` in one
  pod share one readiness, so a `503` from `hbbr`'s `/readyz` takes `hbbs`
  out of the rotation too. The shipped Kubernetes example probes
  `/healthz`; `/readyz` is for a deployment that runs one server per pod.

The checks are L1–L6 (waiting-leg cap), T1–T5 (timing bounds) and H1–H8
(health surface) in `docs/ACCEPTANCE_TESTS.md`.
