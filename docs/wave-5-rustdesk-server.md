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

## Go-preparation and remaining gaps

1. **Stage 2 (next job):** implement the four slices per spec; acceptance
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
