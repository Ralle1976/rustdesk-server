# Wave 5 stage 1 handover — rustdesk-server (benchmark & enterprise blueprint)

Stage-1 spec-freeze wave, zero product code. Nothing was merged, tagged,
deployed or published; the release gate stays closed until the owner decides.
Target branch is `master`; this branch is the merge candidate for the stage.

## Why a zero-code stage is legitimate here

The fleet hard law forbids doc-only waves *without real product progress*.
This stage is the reverse-grill/EGM stage 1 that the four remaining Wave 5
features (per-ID quota, drain mode, metrics endpoint, session history)
require before implementation: every one of them closes a named benchmark
gap from the Wave 4 handover, and the spec freeze is what makes the build
wave startable without re-litigating decisions. No maturity bump was claimed;
`fleet_roadmap` stays at 96% until implementation evidence exists.

## Ist-Stand validation (honest)

- What carries: upstream-compatible hbbs/hbbr, 50/50 tests green (`cargo
  test --locked --all-features`), clippy clean in changed hunks, live relay
  view (`sessions`) and per-session control (`kill`) from Wave 4.
- Where it is short: quota, metrics, history, drain — exactly the gaps the
  Wave 4 handover listed; all four are now specified, none implemented.
- Schieflage being corrected: feature waves so far had no frozen spec wall,
  and `relay_server.rs` / `rendezvous_server.rs` remain upstream-sized single
  modules, which makes parallel feature slicing impossible on the shared
  seam. The blueprint therefore mandates **serial slices** for the build wave
  and keeps the module split gated behind upstream PR sync (#758/#764/#765).

## What landed (docs only)

- `ROADMAP.md` — benchmark pins (upstream OSS, RustDesk Server Pro, managed
  relays), 15-minute substitution test per gap, wave history, honest state,
  Wave 5 (A) V1 core scope / (B) reserved hooks, sequencing, non-goals.
- `docs/SPEC_WALL.md` — functional spec grounded in verified tree facts
  (`RequestRelay.id`/`.uuid` proto fields, `PEERS`/`USAGE`/`SESSIONS`
  registries, console dispatch, no HTTP framework in use): data model, pair-
  up gate order (drain → quota), console commands with explicit argument
  parsing, metrics list with label discipline, trust boundaries, role matrix,
  residual risks, Tier 1/2/3 classification.
- `docs/ACCEPTANCE_TESTS.md` — deterministic observable checks Q1–Q9 (quota),
  D1–D8 (drain), M1–M7 (metrics), H1–H8 (history), C1–C4 (console
  conventions) plus the per-slice verification record the build wave fills in.
- `DESIGN.md` — headless design contract: console grammar (bare = query,
  arg = set), definite answers, metrics exposition format 0.0.4, log
  discipline, forbidden patterns.

## Key decisions (reversible, documented in the spec)

1. Quota key = announced client ID of both legs (`RequestRelay.id`),
   enforced at pair-up only; rejection = close both legs + counted denial.
   No client-protocol change.
2. Metrics: dedicated loopback listener (default `127.0.0.1:21120`), opt-out
   via `METRICS_PORT=0`, hand-rolled minimal HTTP (no framework — `axum` is
   declared-but-unused upstream and stays out of the hot path), text format
   0.0.4, non-identifying labels only.
3. History: memory-bounded ring in hbbr (default 512, `0` disables); the
   relay stays DB-less by upstream design.
4. Drain: process-local console flag; restart clears it (documented).
5. Build wave: serial slices quota → drain → history → metrics, one worker
   at a time on `src/relay_server.rs`, each with tests green before the next.

## Independent cross-family counter-audit

`subq-snap-latest` (different model family from the builder), context-blind,
given only the four blueprint documents:

- A/B separation startable without guessing: 0.999 — pass.
- Acceptance coverage of claimed invariants: 0.982 — pass.
- Threat model sound and honestly scoped (ID spoofing = availability guard,
  not auth boundary): 0.956 — pass.
- Zero-leak clean: 0.953 — pass.
- Console spec consistency: 0.844 — softest gate; resolved by making argument
  parsing explicit (`history clear` checked before numeric parse; invalid
  arguments answer the bare-query output, mirroring `tb abc` / upstream
  `always-use-relay Z` behaviour).
- Completeness score: low confidence (0), not actionable; the self-review
  added the explicit slice ordering pointer to the spec.

## Stage 2 — cross-family EGM & gap veto (this stage)

The dedicated stage-2 counter-audit ran the frozen stage-1 blueprint through
a second, different model family (`subq-savant-1.4`, context-blind, given
only the blueprint documents plus `src/relay_server.rs` for grounding
checks), from the hostile perspective of an enterprise customer's chief
architect, and returned **REJECT** with mandatory sharpenings. Independent
code verification confirmed the two decisive grounding errors:

1. **Final-byte loss:** `relay()` writes `USAGE` only on ≥1s ticks and a
   `break` skips the tick — sessions shorter than one tick record no usage
   at all, longer sessions lose their tail bytes. A history entry and
   `bytes_total` built from the last `USAGE` row would undercount by
   construction.
2. **Invented convention claim:** the spec claimed invalid arguments
   "answer the current state, mirroring `tb abc`" — but `tb abc` is silent
   in the current console (verified in `check_cmd`: parse failure leaves the
   reply empty). The definite-answer convention is a *fork* convention
   (Wave 4's `sessions`/`kill`), now documented as such.

Mandatory sharpenings that landed (zero product code):

- §2.2 rewritten: park-time drain gate (drain = no new waiting legs), atomic
  check-and-increment critical section for the quota gate (concurrent
  same-ID pair-ups can no longer both admit), both announced IDs stored on
  the session for ownership-checked pair-down, structured relay end contract
  (`closed`/`killed`/`error`) with the exact loop-exit mapping (leg recv
  errors classify as `error`, blocklist cut as `killed`), history append
  bound to the ownership-checked teardown.
- Quota-key normalization pinned: non-empty, ≤512 bytes, else refused — no
  truncation (collisions), no sentinel bucket (bypass).
- Targeted quota DoS via ID spoofing documented as a new accepted risk with
  operator levers; history privacy/retention statement (IPs = personal
  data; erasure = ring eviction + `history clear` + restart); denial-warn
  rate rule (one per pair id per denying state).
- Metrics listener hardening pinned (read deadline, request-line cap,
  connection cap, one request per connection, `Connection: close`), bind
  failure fail-soft + warn, exposition correctness (final LF, escaping,
  deterministic order), `denied_total` split by a `reason` label,
  `bytes_total` delta/final accounting.
- Env/upgrade semantics frozen: invalid env → default + warn; `METRICS_PORT=0`
  beats `METRICS_BIND`; defaults rationale (metrics default-on closes the
  "feed my monitoring" benchmark gap, quota default-off preserves upstream
  behaviour); restart semantics table (R1–R6).
- Console aliases pinned (`quota(q)`, `drain(d)`, `history(hy)`); the
  definite-answer fork convention documented honestly; acceptance checks
  rewritten for determinism (Q8–Q12, D4/D9, R1–R6, M1/M3/M5b/M8–M10,
  H1/H8/H9, C1/C5) and the (B) hook list extended (config reload, sink
  trait, instance label, health route, history TTL, rate-limit and
  quota-key-strategy hooks).

Post-sharpening verdict gates (`subq-snap-latest`, different model family,
context-blind, on the sharpened documents) — all pass:

- Grounding matches code + end contract resolves tail loss and closed-vs-error:
  0.9986
- Pair-up atomicity (no concurrent same-ID double admission): 0.9988
- ID normalization (no bypass, no collisions): 0.9995
- Metrics hardening + exposition correctness: 0.9992
- Env/upgrade/restart semantics predictable: 0.9997
- Acceptance checks deterministic as written: 0.9996
- (B) hooks reserved without promised behaviour: 0.9993
- Final verdict — implementation may start without re-litigating core
  accounting, concurrency or abuse decisions: 0.9976 → **PASS**

Post-sharpening verdict: **PASS** for the implementation stage — the build
wave can start on the sharpened spec without re-litigating core accounting,
concurrency and abuse decisions.

## Go-preparation and remaining gaps

1. **Next job (implementation stage):** implement the four serial slices
   (quota → drain → history → metrics) per the sharpened spec; acceptance
   record appended to `docs/ACCEPTANCE_TESTS.md`; roadmap maturity only
   moves with that evidence.
2. **Owner GO pending (unchanged):** release tag `1.1.17` and upstream PR
   sync (#758/#764/#765) — still `waiting_go`; this stage changes nothing
   about that decision.
3. **Module split** stays gated behind the upstream sync (Wave 6 candidate).
4. Docs of shipped config (`docs/environment-variables.md`, `CHANGELOG.md`)
   are intentionally untouched: they describe what *is* shipped, and the new
   env knobs (`MAX_SESSIONS_PER_ID`, `HISTORY_CAPACITY`, `METRICS_PORT`,
   `METRICS_BIND`) land there only when their feature ships — no spec/doc
   drift.

## Stage 4 — final acceptance, defensive self-pentest & cross-audit

Stage-4 QA on `fleet/job-mxhh202r-ce4285` (2026-12-10), building on the
stage-3 branch (`7706cf9`, merged to `master`). Nothing was tagged, deployed
or published; the release gate stays closed.

### Baseline

- `cargo test --locked --all-features`: the stage-3 tree was green at 68/68;
  the stage-4 tree is green at **71/71** (18 lib, 36 hbbr unit, 17 real-binary
  integration tests) after the two fixes below.
- `cargo clippy --locked --all-features --all-targets`: exits clean; the only
  `relay_server.rs` findings are the two pre-existing upstream warnings
  (websocket handshake callback error size, websocket `recv` error
  construction), both outside the changed hunks.
- E2E smoke on a real `hbbr`: loopback console answers `h`, `quota`,
  `quota abc`, `drain`, `drain on|off`; a scrape returns HTTP 200, text
  format 0.0.4, a final LF and `rustdesk_build_info{version="1.1.17"}`;
  `POST /metrics` and `GET /nope` answer 404; the process listens on the relay
  port, the derived websocket port and `127.0.0.1:<METRICS_PORT>` only; a dial
  to the host's non-loopback address is refused. No UI/3D/game surface exists,
  so desktop/mobile screenshots are not applicable — the operator surfaces are
  the text transcripts.
- Zero-leak scan over the stage-4 diff: clean.

### Defensive self-pentest (Stufe 3, own local process only)

- **Tier 1 (exposure/authz):** only `GET /metrics` is served; every other
  method/path gets 404 + close (M2). The metrics listener binds `127.0.0.1`
  by default and refuses non-loopback dials (M3); a wider bind is the
  documented `METRICS_BIND` operator decision. The loopback console cannot be
  reached from a non-loopback peer (C3, existing Wave 4 test);
  `quota`/`drain`/`history` add no transport and no role. The OSS server has
  no account/RBAC layer, so IDOR/role-bypass reduces to the loopback
  boundary; no new bypass was found.
- **Tier 2 (privacy/storage):** metrics labels stay `reason` (two fixed
  values) and `version` — no IDs, pair ids or IPs (M6). History is
  memory-only, bounded by `HISTORY_CAPACITY`, erasable via eviction,
  `history clear` and restart; hbbr has no upload path.
- **Tier 3 (SAST/zero-leak):** clippy clean in changed hunks; no new
  `unwrap()`/`expect()` outside tests; zero-leak scan clean.

### Cross-family counter-audit

Independent `subq-savant-1.4` audit (different model family than the
builder), context-blind, given `src/relay_server.rs`, `docs/SPEC_WALL.md` and
the integration tests, returned two confirmed defects and explicitly no
further finding in metrics hardening, byte/tail accounting or end-reason
classification:

1. **Quota slot leak on pair-id reuse (accounting).** A second pair-up with a
   client-chosen pair id overwrote the live pair's `SESSIONS` entry; when the
   first pair ended, the ownership check skipped `release_pair_ids`, so its
   per-ID slots stayed charged until restart. A live cap then read as
   permanently full for those IDs.
2. **Unescaped pair ids on operator surfaces (injection).** `sessions` and
   `history` printed `RequestRelay.uuid` raw, and four pair-up/denial log
   lines did the same; a crafted pair id containing newline/control
   characters could forge console reply lines and log lines. Announced IDs
   were already escaped via `display_id`.

Both are classified **local_patch** — no architectural ripple, no AI-slop, no
rollback trigger — and fixed on this branch with regression tests:

- `finish_pair` owns the single teardown path: the ended pair always releases
  the slots it took (from the stored entry's own IDs while it still owns the
  entry, otherwise from the IDs it announced at admission), while the
  replacement entry and its history stay untouched.
- Pair ids are escaped with `display_id` in the `sessions`/`history` replies
  and in the pair-up/denial log lines; `kill` still matches the raw id.

Residual (accepted, documented): a pair whose entry was replaced by the same
pair id is not visible in `sessions`, is undercounted by the
`sessions_active` gauge, and its history entry is skipped by the
ownership-checked teardown. Quota accounting is no longer affected; a
pair-id-collision policy stays a later hook.

### Stage-4 verdict

**PASS** for Stage 5 (PR readiness): full suite green, E2E/pentest/Tier-1–3
checks pass, cross-family findings fixed and regression-tested. The release
tag `1.1.17` and the upstream PR sync (#758/#764/#765) remain `waiting_go`.

Post-fix calibrated gates (`subq-snap-latest`, different model family,
context-blind, on the fixed `src/relay_server.rs`): slot release complete
0.9993; "a quota leak or unescaped pair id remains" 0.0044 (i.e. no);
escaping consistent with raw `kill` matching 0.9993; release gate closed
0.9997 — all pass.

## Stage 5 — PR readiness, consolidation check & wave handover

Stage-5 QA on `fleet/job-mxhhm9lk-d3a65c` (2026-12-10). Nothing was tagged,
deployed or published; the release gate stays closed.

### Consolidation state (honest finding)

At stage start, `origin/master` had already been fast-forwarded to the
stage-4 tip `f9f30ae` — the whole Wave 5 chain (spec freeze, EGM sharpening,
the four guardrail slices, both cross-audit fixes) is consolidated into
`master`, with no open PR and no unmerged stage branch left. The portfolio
ledger's snapshot ("Wave 4 on `master` @ `fe14d90`, stage-4 branch in merge
preparation") was therefore stale: the merge preparation it demands is
already factually done. This stage's branch is `master` plus this stage-5
handover commit only; a later consolidation is a plain fast-forward. The
release tag `1.1.17` and the upstream PR sync (#758/#764/#765) remain
`waiting_go` — this stage changes nothing about that decision.

### Independent re-verification (fresh runs on this branch, not carried over)

- `cargo test --locked --all-features`: **71 passed / 0 failed**, split
  exactly as documented — 18 hbbs lib unit, 36 hbbr bin unit, 17 real-binary
  integration tests (quota 3, drain 1, history 1, metrics 1, plus the older
  relay/hbbs binaries).
- `cargo clippy --locked --all-features --all-targets`: no finding inside any
  Wave 5 hunk. The two `relay_server.rs` findings (websocket handshake
  callback at ~1094, websocket `recv` error construction at ~2230) are the
  known pre-existing upstream warnings, outside the changed hunks; all other
  warnings live in upstream files this wave never touched.
- Zero-leak gate over the five Wave 5 commits: clean — no secrets, no
  absolute local paths, no private IPs/hostnames, no AI artifacts. The only
  non-loopback address material is RFC 5737/3849 documentation addresses in
  tests and the project's own public GitHub URL in the wave-4 reference.
- Doc-drift check: every hardening constant quoted in `CHANGELOG.md` and
  `docs/environment-variables.md` matches the code (2 KiB request-head cap,
  8 concurrent metrics connections, 10 s read deadline, 512-byte quota key,
  metrics port 21120, env cap bound 65535). No drift.
- Deep review of the shipped guardrail logic (gate order drain → quota,
  atomic check-and-increment, admit↔release dedup symmetry for legs sharing
  one ID, ownership-checked teardown on pair-id reuse, `saturating_sub`
  final-byte remainder in `RELAYED_BITS_TOTAL`, metrics 404 discipline):
  **no new defect found**. Both stage-4 cross-audit fixes were re-verified
  line by line and are correct.

### Ready-to-merge statement

`master` @ `f9f30ae` is the merge-ready Wave 5 state: full suite green,
clippy clean in changed hunks, zero-leak clean, docs consistent with code.
This branch adds only this handover record. The `waiting_go` items (tag
`1.1.17`, upstream PR sync) stay behind owner GO, as decided.

## Wave 6 discovery gaps (customer & competitor view)

Grounded in the `ROADMAP.md` benchmark pins (upstream OSS, RustDesk Server
Pro, managed relays) and this stage's review. Ordered by customer pull:

1. **Remote operator story.** The guardrails are loopback-console-only; a
   managed relay competitor ships a web UI/API. The non-goal (no Pro-parity
   web console) stands, but the cheapest customer-facing fix is a documented
   remote-operation recipe (SSH tunnel / authenticated read-only reverse
   proxy for `/metrics`) — operators today must be on the box.
2. **Persistent audit trail.** History is a memory ring; forensics/SLA
   proof dies with the process. The reserved (B) hooks — JSONL/file sink
   with redaction policy, sink trait, history TTL — are the first real
   customer pull; SQLite persistence stays behind a demonstrated need.
3. **hbbs observability half.** Metrics cover hbbr only; the reserved
   `rustdesk_hbbs_*` namespace (registrations, punch requests, online
   status) is unbuilt, so monitoring still shows half the fleet.
4. **Abuse surface beyond the pair gate.** Waiting-leg cap and per-IP quota
   key hooks are unimplemented, and the stage-4 residual stands: a pair
   whose entry was replaced by a reused pair id is invisible in `sessions`,
   undercounted by `sessions_active`, and skipped in history — a pair-id
   collision policy is still owed.
5. **Multi-instance operations.** Drain is process-local (documented), no
   instance label, no health/readiness route — fleet-wide drains are
   per-node console calls and aggregator scrapes cannot distinguish relays.
6. **Structural debt.** The module split of the upstream-sized
   `relay_server.rs` / `rendezvous_server.rs` stays gated behind the
   upstream PR sync (#758/#764/#765); together with tag `1.1.17` it fires
   the moment owner GO arrives.
