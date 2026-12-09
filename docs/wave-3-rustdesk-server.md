# Wave 3 handover — rustdesk-server

Status after the Wave 3 product pass (reverse-grill/EGM review → implementation →
verification). Target branch is `master`. Nothing was deployed, published or
tagged; the release gate stays closed until the owner decides.

## Feature / fix: forced relay must also cover same-intranet peers

Upstream issue #677: with `ALWAYS_USE_RELAY=Y`, clients behind the same public
IP (or on the same LAN) still connect directly. `hbbs` marked the punch-hole
request as `SYMMETRIC` to force a relay, but then evaluated the same-intranet
shortcut without looking at the flag and answered `FetchLocalAddr`. The peers
exchanged local addresses, connected over the LAN, and `hbbr` never saw a
session — so the operator's forced-relay policy was silently bypassed. The same
applies to the runtime `always-use-relay Y` console command.

The fix is the same behaviour as upstream PR #749: `is_same_intranet` is now a
pure helper that returns false when relaying is forced, so those peers take the
normal `PunchHole` path with the forced-relay NAT type. Behaviour without the
flag and for WebSocket requests is unchanged.

| `force_relay` | Wire path | Same public IP / both LAN | Different peers | WebSocket |
|---|---|---|---|---|
| off | — | `FetchLocalAddr` | `PunchHole` | `PunchHole` |
| on | — | `PunchHole`, `nat_type=SYMMETRIC` | `PunchHole`, `nat_type=SYMMETRIC` | `PunchHole` |

## Internal EGM review (no user questions)

- **Product/benchmark:** `ALWAYS_USE_RELAY` is an operations/security switch in
  the reference product; a direct path defeats its purpose. The 15-minute test
  is: enable the flag, connect two clients behind one NAT, expect traffic on
  `hbbr` — before the fix there is none, after the fix the request is forced
  onto the punch-hole/relay path.
- **Architecture:** one pure decision function with the existing call site; no
  redesign of the punch-hole state machine. The flag is read per request, so
  the console toggle applies to running servers without a restart.
- **Handling/UX:** no UI. Both handling paths (startup environment value and
  runtime console) are covered by the integration test; the console reply text
  is unchanged.
- **Security/zero-leak:** the fix closes a policy bypass for same-NAT peers. No
  new user data is logged. Tests use loopback and documentation address ranges
  only (RFC 5737 / RFC 3849).
- **QA:** unit matrix plus a real-binary integration test. Negative proof: with
  the `force_relay` guard temporarily removed, the integration test fails at
  `ALWAYS_USE_RELAY did not disable the same-intranet local-address shortcut`;
  with the guard restored it passes.
- **Deliberate debt:** `src/rendezvous_server.rs` stays a single 1730-line
  upstream module. Splitting it now would bury a one-function fix in a large
  refactor and break cherry-picking against upstream PR #749. Tracked as a
  separate refactor wave.

## What landed

- `src/rendezvous_server.rs`: `is_same_intranet` helper honours `force_relay`;
  unit test covers same public IP (IPv4 and IPv6), same LAN, unrelated peers,
  WebSocket requests, and the forced-relay case for each.
- `tests/always_use_relay_punch_hole.rs`: starts the real `hbbs` with
  `ALWAYS_USE_RELAY=Y`, registers a peer over UDP, sends the supported TCP
  punch-hole request from the same loopback IP and inspects the message hbbs
  forwards to the peer. It then toggles `always-use-relay N` and `Y` over the
  loopback console and asserts that the routing flips immediately.
- `CHANGELOG.md`, `docs/environment-variables.md`: the forced-relay semantics
  now state that same-public-IP/same-LAN peers are included.

## Verification evidence

- `cargo build --locked`: success.
- `cargo test --locked`: **43 passed, 0 failed** — hbbs library 18, hbbr
  library 16, integration 9 (`always_use_relay_punch_hole`, console, protobuf
  recursion, RegisterPk response, relay frame survival, port bounds ×3, relay
  session bound), doc tests 0. The one-off `register_pk_response` flake from
  Wave 2 did not reproduce.
- Zero-leak review of the full diff: no secrets, no absolute local paths, no
  private IP addresses or hostnames, no AI artifacts. The new tests use
  loopback and RFC 5737 / RFC 3849 documentation addresses only.

## Go-preparation and remaining gaps

1. **Release tag (owner GO required).** Latest tag is `1.1.16`; `Cargo.toml`
   already says `1.1.17` and the `Unreleased` changelog section covers this
   branch. Recommendation: cut `1.1.17` from `master` after merging this
   branch. No tag was created and nothing was published.
2. **Upstream PRs #758 / #764 / #765** are open and mergeable-clean. The test
   findings from their reviews are already addressed on the fork (non-loopback
   relay connections, source-address lookup before spawn, both-endpoint
   readiness, forced insert failure, UDP port availability); the PR branches
   themselves still point at the older commits. Pushing those updates is an
   outward-facing action and needs an owner decision.
3. **Upstream PR #749** implements the same #677 fix. The fork's helper takes
   the combined `both_lan` flag, which is semantically identical; keep the
   fork-local implementation until #749 is merged upstream.
4. **Flake watch.** `register_pk_response` passed in the full-suite run; keep
   watching the UDP readiness probe timing if it recurs.
5. **Optional consolidation.** Port parsing of `hbbs` and `hbbr` still lives in
   two `main()` functions with different environment semantics; a shared parse
   helper remains a candidate for a dedicated refactor wave.

## Wave 3 QA consolidation (cross-audit pass)

An independent cross-family audit (subq-savant-1.4, model family distinct from
the builder) reviewed the Wave 3 diff. Verdict: the forced-relay fix is a real
end-user fix and the integration test discriminates the bug — with the old
helper the test receives `FetchLocalAddr` and fails. No defect was found in
`is_same_intranet` or its call site.

Findings were verified against the repository before acting:

- **Fixed (local_patch):** `always_use_relay_punch_hole` spawned `hbbs`
  without capturing its output, so the changelog's claim that integration
  tests capture the spawned server's output was not true for this test. All
  integration tests that spawn `hbbs`/`hbbr` now pipe the child's
  stdout/stderr into a log file inside the test's temporary directory and
  include that log when start-up fails.
- **Fixed (local_patch):** the test environments now also scrub a stray
  `TEST_HBBS` so the caller's shell cannot point hbbs' start-up self-check at
  a foreign target (`BIND` affects `hbbr` only, and the relay tests bind via
  `-p`, so it is not scrubbed).
- **Accepted:** fixed readiness/receive timeouts stay as they are; they match
  the parameters of the existing suite and were stable across runs. Changing
  them would diverge the Wave 3 test from the established pattern.
- **Accepted:** the upstream architectural limitation stands: `ALWAYS_USE_RELAY`
  is advisory to the client (hbbs stops advertising the shortcut and marks the
  NAT type; it cannot stop a modified client from dialing directly). Not
  addressable server-side, inherited from upstream.
- **Rejected (false positive):** the audit claimed the changelog's "console
  command leaves the relay list untouched" test claim was unbacked;
  `console_always_use_relay` asserts exactly that (`rs` output stays verbatim
  before/after the toggles).

Final verification after the fixes: `cargo build --locked` and
`cargo test --locked --all-features` pass with **43 passed, 0 failed**; clippy
reports no errors or unused warnings. No secrets, absolute local paths, private
IPs, or AI artifacts in the diff.

## Wave 3 stage 3: PR readiness (independent re-verification)

The consolidation stage re-verified the merge candidate on top of the previous
two stages (`plan_and_implement` and `verify_and_visual_proof`, both contained
in the branch chain; `master` fully integrated) instead of trusting the earlier
reports:

- `cargo build --locked`: exit 0.
- `cargo test --locked --all-features`: **43 passed, 0 failed** (hbbs library
  18, hbbr library 16, integration 9, doc tests 0) — matches the numbers above.
- `cargo clippy --all-features --all-targets`: exit 0. Every warning points at
  pre-existing upstream code (`libs/hbb_common`, older parts of
  `src/rendezvous_server.rs`, `tests/protobuf_recursion.rs`); none falls inside
  the changed hunks, and per editing hygiene those are left untouched.
- Zero-leak gate over the full `master...` diff re-run: no secrets, no absolute
  local paths, no private IPs or hostnames, no AI artifacts in the diff or the
  commit messages. Tests bind loopback only and use RFC 5737 / RFC 3849
  documentation addresses; the port helper deliberately scans fixed non-ephemeral
  bands.
- Release state unchanged: latest tag `1.1.16`, `Cargo.toml` at `1.1.17`,
  everything new under the `Unreleased` changelog section.

Merge candidate: branch `fleet/job-mxglsvi3-f58562` → `master`, opened as
PR #1 (https://github.com/Ralle1976/rustdesk-server/pull/1).
Nothing was merged, tagged, deployed or published by this stage.
