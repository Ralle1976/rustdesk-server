# DESIGN.md — rustdesk-server (fork)

Design contract for a headless Rust server. There is no GUI, no web
frontend and no colors to pick: the "surface" an operator touches is the
loopback console, the log stream, the metrics exposition and — since the
Wave 6 audit sink — the optional JSONL audit file. This document
pins how those surfaces look and feel, so every wave ships the same
operator experience. (A future web console, if ever built, must re-pass the
`anti-slop-design` standard before a single line of CSS.)

## Aesthetic direction

- Domain & references: infrastructure tools that respect the terminal —
  upstream `rustdesk-server`'s plain console answers, and the reply style of
  classic network daemons (ftp/redis style one-shot command ports).
- Surface mode: raw text over TCP, ASCII only, no ANSI colors, no emoji, no
  box-drawing in machine-read outputs.

## Console contract

- **Command grammar:** `bare command` queries, `command <arg>` sets — with a
  long name plus a short alias, and every command listed in `h` help. New
  commands follow it exactly (`quota(q)`, `drain(d)`, `history(hy)`,
  `waitcap(wc)`; existing style: `tb`, `sb`, `sessions(s)`, `kill(k)`).
- **Answers:** exactly one response per command connection. Query answers
  are value lines or stable line lists. Wave 5 commands answer setters like
  their bare query (`drain on` answers `DRAINING: on`) — a deliberate fork
  addition, because the upstream console answers setters not at all
  (`tb 512` is silent); Wave 4's `sessions`/`kill` already follow the fork
  convention.
- **Definite answers:** an invalid argument never silently does nothing — it
  answers the current state (Wave 5 commands, Wave 4's `kill`
  `true`/`false`). Fork convention again: upstream setters and unparseable
  arguments are silent (`tb abc` produces no output). An operator must
  always learn what the server decided. A token that is no command answers
  `unknown command: <token>` on both consoles; a connection that sends
  nothing (a readiness probe) still gets nothing.
- **Line formats:** stable column order, space-separated, consistent decimal
  formatting (`{:.2}MB`, `{kb/s}kb/s` as today). The `history` line is a
  strict superset of the `sessions` line so an operator learns one shape.
- **Escaping:** client-chosen text (announced IDs and pair ids) is opaque and
  escaped (`\x..` for control characters, `\\` for backslash) before it
  reaches a reply line; a crafted id must never forge an extra line. An
  announced ID the client did not send reads as `-`: the first-party
  controlled leg announces none, and an empty column would look broken.
- **Numbers:** plain ASCII digits, SI-friendly suffixes as in the existing
  commands (no locale formatting).
- **Errors:** one `warn` log line per denied action; console replies stay
  factual (`true`/`false`, state echoes), never apologetic prose.

## Metrics exposition contract

- Prometheus text format **0.0.4**, `Content-Type: text/plain; version=0.0.4`.
- Namespaces `rustdesk_relay_*` (relay) and `rustdesk_hbbs_*` (rendezvous);
  `rustdesk_build_info` opens both expositions.
- Every metric carries HELP and TYPE lines; counters end in `_total`; gauges
  do not.
- **Label discipline:** low-cardinality, non-identifying labels only:
  `version`, plus one outcome label with a fixed value set (`reason` on the
  relay, `result` on hbbs). No client IDs, peer ids, pair ids, IP addresses,
  no per-session or per-peer series.
- One exposition block per scrape, deterministic line order (metric name
  order), no timestamps. Counters reset to 0 on process restart — standard
  Prometheus reset semantics.
- **Listener hardening:** one request per connection, then close
  (`Connection: close`); read deadline 10s; request line + headers capped
  at 2 KiB; at most 8 concurrent connections; bind failure is fail-soft
  (one `warn`, the server keeps serving, endpoint stays down).
- **Exposition correctness:** every line LF-terminated with a final LF;
  label values escaped (`\`, `"` and newline); only `GET /metrics` returns
  200; anything else 404 + close.

## Health surface contract

- A listener of its own, loopback by default (`HEALTH_PORT` /
  `HBBS_HEALTH_PORT`), independent of the metrics listener: switching the
  metrics off keeps the health routes reachable.
- `GET /healthz` → `200` + `ok`: the process serves. `GET /readyz` → `200` +
  `ready`, or `503` + `not ready` while `hbbr` drains. Every other method or
  path → `404` + close.
- The same transport hardening as the metrics endpoint: one request per
  connection, 2 KiB request head, 10 s read deadline, at most 8 concurrent
  connections, fail-soft bind.
- The answers carry no counter, no address, no identifier — widening the bind
  publishes two fixed strings and nothing else.

## Audit file contract

- The audit file (`AUDIT_SINK_FILE`) is a machine surface like the metrics
  exposition: **JSONL**, one compact JSON object per finished session, one
  line, LF-terminated, one file per relay instance.
- serde_json escapes the attacker-chosen ids (pair id, announced IDs), so a
  crafted id cannot forge extra lines — the same guarantee `display_id`
  gives the console and log lines.
- Redaction policy: leg addresses default to `<redacted>` (IPs are personal
  data); `AUDIT_SINK_REDACT=off` is the operator's explicit opt-out.
  Created files get owner-only permissions (0600). Erasure = deleting the
  file; `history clear` touches only the memory ring.
- Failure discipline matches the logging contract: one `warn` per failing
  sink (latch: further failures stay silent until a write succeeds), the
  relay never stops relaying over the audit file.

## Logging contract

- Levels: `info` for lifecycle lines (pair-up/teardown, listener binds),
  `warn` for denials and failures, one line per event — no per-leg spam.
  Denial warns are rate-limited per pair id while the denying state
  persists, so retry storms stay bounded.
- No secrets, no key material, no absolute local paths in log lines.
- Client-chosen pair ids are escaped like console reply text before they
  reach a log line, so a crafted id cannot forge log entries.
- Address lines use the same `<ip>:<port>` shape the console already prints.

## Layout & elevation (applies to the text surfaces)

- Blank-line separation only where a block boundary helps a human
  (`h` help groups, multi-line query answers); metric exposition uses the
  standard HELP/TYPE/sample grouping.
- No decorative separators (`====`), no banner art.

## Typography

- Monospace terminal, ASCII only; no fonts to choose. Help text wraps at
  ~80 columns.

## Motion

- None (headless). Not applicable by construction.

## Forbidden in this repo

- ANSI color codes or emoji in console/metrics/log output.
- Interactive (multi-line, prompt-based) console protocol — the console is
  one-shot per connection.
- Identity-bearing metric labels or logged key material.
- Any new non-loopback listener without an explicit, documented environment
  variable the operator sets deliberately.
- AI-purple anything — there is no UI, and if one ever appears it starts
  from the `anti-slop-design` hard bans, not from scratch.
