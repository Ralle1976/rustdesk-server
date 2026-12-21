# Wave 6 — persistent audit trail (stage 1)

Continuation doc for the audit-trail slice picked from the Wave 6 discovery
gaps (`docs/wave-5-rustdesk-server.md`, gaps section). Wave 5 shipped the
quota, drain, history and metrics guardrails as frozen spec; Wave 6 stage 1
implements the first of the six discovery gaps: the **persistent audit
trail** — the gap the benchmark pins call "the first real customer pull".

## What landed (stage 1)

- **Audit sink seam** (`src/audit_sink.rs`): the `AuditSink` trait stays the
  reserved seam for later sinks (SPEC_WALL (B) hooks); the JSONL `FileSink`
  is the V1 implementation. `AUDIT_SINK_FILE` unset keeps the relay
  memory-only — the default is upstream behaviour, so the slice is backward
  compatible and zero-leak by construction.
- **Redaction policy** (SPEC_WALL §3's un-freeze condition): leg addresses
  default to `<redacted>`; `AUDIT_SINK_REDACT=off` is the operator's
  documented opt-out. Announced IDs stay clear — they are the operational
  identity and correlate the audit file with the console and metrics
  surfaces, which also show them clear.
- **Superseded truth**: a pair whose `SESSIONS` entry was replaced by a
  concurrent pair-id reuse still gets its audit line (`superseded: true`),
  so an attacker cannot erase their own trail by racing a same-pair-id pair.
  The stage-4 residual (replaced pairs skipped by `record_history`) stays
  as-is for the memory ring; the audit file keeps the truth regardless.
  (Lists the stage-5 record's open follow-up as closed.)
- **JSONL contract** (DESIGN.md "Audit file contract"): one compact JSON
  object per finished session, serde_json escaping (a crafted pair id
  cannot forge extra lines), one open-per-write (append+create) so a
  logrotate move/delete cannot wedge the sink, 0600 on created files, one
  `warn` per failing sink (latch re-armed by the next successful write).
  The relay never stops relaying over the audit file.
- **Env knobs** (`docs/environment-variables.md`): `AUDIT_SINK_FILE`,
  `AUDIT_SINK_REDACT` (`on` default / `off` / invalid → warn + default,
  per the frozen env contract). A set `AUDIT_SINK_REDACT` without a file is
  a misconfiguration hint, not a silent no-op.
- **Tests**: 5 unit tests in `src/audit_sink.rs` (hostile ids, `off`
  opt-out, 8-thread concurrent append, warn-latch flip/recover, `from_env`
  default) and 3 integration tests in `tests/relay_audit_sink.rs` (default
  redaction with ring independence, `off` opt-out with a clear-address
  assertion that never prints the host IP, superseded truth on pair-id
  reuse) against the real hbbr binary.
- **Docs**: DESIGN.md audit-file contract, SPEC_WALL §6 amendment (the
  "never persisted" rule from §3 is now conditional: it holds until the
  redaction policy exists — it exists), CHANGELOG entry, acceptance checks
  A1–A10 with a verification record.

## Key decisions (incl. critic triage)

A Minimax critic (cross-family second opinion) challenged the draft plan;
triage outcome, documented here for the record:

- **Adopted**: superseded-truth audit lines for pair-id-reuse victims (the
  stage-4 residual's audit-side closure), 0600 on created audit files, a
  boot `info` line naming sink + redaction state (operator visibility), and
  the extra unit tests (hostile ids, latch, concurrency).
- **Rejected, with reasons**: a log-only sink (does not satisfy the gap:
  forensics/SLA proof must survive the process); HMAC-anonymized IDs
  (breaks the cross-surface correlation with console/metrics); a
  case-insensitive env parser (breaks the frozen env contract's strictness);
  built-in rotation (operators already have logrotate; the one-open-per-write
  pattern is rotation-safe by construction). A sink-internal mutex was
  dropped as unnecessary: each write opens its own handle, so writes are
  independent; the latch is atomic.
- **Consciously accepted**: sync per-write I/O (audit records are per
  session end, not per packet — no hot path); addresses redacted by
  default, not removed (an opt-out must stay possible for forensics);
  `bytes = total_bits / 8` (verified against the console's `/8` conversion);
  the sink module lives inside the hbbr binary crate next to
  `relay_server`, because the module split is gated behind the upstream
  PR sync (#758/#764/#765).

## Gates (stage 1)

- `cargo test --locked --all-features`: **79 passed, 0 failed** (18 lib,
  41 hbbr unit, 20 integration across 15 files).
- `cargo clippy --locked --all-features --all-targets`: clean in every
  changed hunk; the two pre-existing upstream findings remain
  (`relay_server.rs:1129`, `relay_server.rs:2265`).
- Zero-leak scan of the slice diff: PASS (RFC 5737 test literals only,
  no secrets, no absolute local paths, no AI artifacts).

## Remaining Wave 6 gaps (updated order)

1. **Remote operator story** — now the top gap: the guardrails are
   loopback-only; the cheapest customer-facing fix is the documented
   remote-operation recipe (SSH tunnel / authenticated read-only reverse
   proxy for `/metrics`).
2. **hbbs observability half** — the reserved `rustdesk_hbbs_*` namespace
   (registrations, punch requests, online status) is unbuilt.
3. **Abuse surface beyond the pair gate** — waiting-leg cap, per-IP quota
   key hooks, and the pair-id collision policy owed by the stage-4 residual
   (the audit side is closed by the superseded line; the ring/metric side
   still undercounts replaced pairs).
4. **Multi-instance operations** — instance label, health/readiness route,
   fleet-wide drain story.
5. **Structural debt** — the `relay_server.rs` module split stays gated
   behind the upstream PR sync (#758/#764/#765), together with tag
   `1.1.17`.

Nothing is merged, tagged or deployed by this stage; the release tag and
the upstream PR sync remain `waiting_go`.
