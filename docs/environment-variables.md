# Configuration & Environment Variables

This document is the single reference for every option that the open‑source
RustDesk server binaries (`hbbs`, `hbbr`) understand: command‑line flags,
environment variables, and configuration files.

> **TL;DR** — For most people the command‑line flags shown by `hbbs --help` /
> `hbbr --help` are all you need. Environment variables are an alternative way to
> set the same options, plus a handful of extra tuning knobs that have no flag.

---

## How configuration is loaded

Both servers read their configuration from the following sources. For
**`hbbs`** the order of precedence, from highest to lowest, is:

1. **Command‑line flag** (e.g. `-p 21116`, `-k mykey`)
2. **`--config <file>`** — an INI file passed with `-c`/`--config`
3. **`.env`** — an INI file named `.env` in the working directory
4. **Inherited process environment** — variables exported before launch

A value set by a higher source overrides the same value from a lower one. Under
the hood every source is turned into a process environment variable, and the
code then reads that variable — so "flag", "config file" and "env var" are just
three ways to set the same thing.

For **`hbbr`** the precedence is: **flag** (`-b`, `-p`, `-k`) → **`.env`** →
**inherited environment**.

`RUST_LOG` is an exception to these rules. Both binaries initialize logging
before loading `.env` (or `hbbs`'s `--config` file), so `RUST_LOG` must be set
in the inherited process environment.

---

## `hbbs` — ID / rendezvous server

| Variable | CLI flag | Default | Description |
|---|---|---|---|
| `KEY` | `-k`, `--key` | `-` | Public key clients must use, a base64 secret key, or `-` / `_` to load or generate a key pair (`id_ed25519`, `id_ed25519.pub`). `-` and `_` have the same behavior, so explicitly passing `-k _` to `hbbs` is unnecessary. An explicitly empty value disables key validation; see [Keys](#keys-and-encryption). |
| `BIND` | `-b`, `--bind` | all interfaces | **Available since 1.1.17.** Local IPv4 or IPv6 address on which all `hbbs` TCP, UDP, and WebSocket listeners bind. This does not change the addresses advertised to clients. Supported by `--config`, `.env`, and the inherited environment. |
| `PORT` | `-p`, `--port` | `21116` | Main TCP/UDP listening port. `hbbs` also binds `PORT-1` (NAT type test) and `PORT+2` (WebSocket), so it must be between 3 and 65533; any other value is refused at start‑up. |
| `RELAY-SERVERS` | `-r`, `--relay-servers` | *(empty)* | Optional relay server override handed to clients, as comma-separated `host` or `host:port` values. Leave empty when `hbbr` uses the same address as `hbbs` and the standard port `21117`; clients derive it automatically. Set this only when the relay uses a different IP/hostname or a non-standard port. |
| `RMEM` | `-M`, `--rmem` | `0` (system default) | UDP receive‑buffer size in bytes. Raise the OS limit first: `sudo sysctl -w net.core.rmem_max=52428800`. |
| *(config file)* | `-c`, `--config` | *(none)* | Path to an extra INI config file (see precedence above). |
| `TEST_HBBS` 🅴 | *(none)* | *(auto)* | UDP self‑test target checked at start‑up. Set to `no` to skip the check (useful behind some NATs/proxies), or to an explicit `host:port`. |
| `ALWAYS_USE_RELAY` 🅴 | *(none)* | `N` | `Y` forces every session through a relay (disables direct/hole‑punched connections), including peers behind the same public IP or on the same LAN, which would otherwise take the local‑address shortcut and never reach the relay. At runtime, send `always-use-relay Y` or `always-use-relay N` to the `hbbs` [loopback console](#runtime-console). |
| `DB_URL` 🅴 | *(none)* | `./db_v2.sqlite3` | Path/URL of the SQLite database file. See [Database](#database). |
| `MAX_DATABASE_CONNECTIONS` 🅴 | *(none)* | `1` | Size of the SQLite connection pool. |
| `MAX_PUNCH_REQUESTS` 🅴 | *(none)* | `100000` | Number of punch-request records kept in memory for the `punch-requests` [console](#runtime-console) command; the oldest is dropped when full. `0` disables recording. |
| `MAX_MESSAGE_KB` 🅴 | *(none)* | `64` | Largest message, in KiB, that `hbbs` accepts on its TCP and WebSocket listeners; a connection that sends a bigger one is dropped. Capped at `65536`. The default fits an online-status query for about 5000 standard 9–10 digit IDs, fewer with long custom IDs; a client whose query is too big shows no online status. |
| `DISABLE_UPDATE_CHECK` 🅴 | *(none)* | unset (check enabled) | `1` / `true` / `yes` (case-insensitive) switches off the start-up and daily version check against the RustDesk update API and logs one `info` line at start-up. Anything else — including `0`, `false` and unset — keeps upstream behaviour (check enabled). |
| `HBBS_METRICS_PORT` 🅴 | *(none)* | `21121` | Port of the read‑only metrics listener, which serves `GET /metrics` in Prometheus text format 0.0.4. `0` disables the listener regardless of `HBBS_METRICS_BIND`. An unparseable or out‑of‑range value falls back to `21121`. |
| `HBBS_METRICS_BIND` 🅴 | *(none)* | `127.0.0.1` | Bind address of the metrics listener. The default keeps it loopback‑only; widening it is an explicit operator decision — put a reverse proxy with authentication in front. An unparseable value falls back to loopback. |
| `HBBS_HEALTH_PORT` 🅴 | *(none)* | `21123` | Port of the read‑only health listener, which serves `GET /healthz` and `GET /readyz`. `0` disables the listener regardless of `HBBS_HEALTH_BIND`. An unparseable or out‑of‑range value falls back to `21123`. |
| `HBBS_HEALTH_BIND` 🅴 | *(none)* | `127.0.0.1` | Bind address of the health listener. The default keeps it loopback‑only; widening it publishes two fixed strings and nothing else — no counters, no identifiers. An unparseable value falls back to loopback. |

🅴 = set through the inherited process environment.

> `PORT_FOR_API` / `KEY_FOR_API` are only used by RustDesk Server **Pro** and its
> API; they have no effect in the open‑source server.

### hbbs metrics

The metrics knobs are read once at start‑up and have no CLI flag. The listener
follows the `hbbr` conventions: `GET /metrics` in Prometheus text format 0.0.4
(`Content-Type: text/plain; version=0.0.4`), one request per connection, and
every other method or path gets a `404`. If the port is already in use `hbbs`
keeps serving without metrics and logs one `warn`.

| Metric | Type | Meaning |
|---|---|---|
| `rustdesk_hbbs_register_peer_total` | counter | `RegisterPeer` messages accepted over UDP. The server's own keep‑alive registration, sent once per second, is not counted. |
| `rustdesk_hbbs_register_pk_total` | counter | `RegisterPk` requests received over UDP and over TCP. |
| `rustdesk_hbbs_punch_requests_total{result}` | counter | Punch‑hole requests by the outcome of the reply: `punch`, `fetch_local_addr`, `id_not_exist`, `offline`, `license_mismatch`. |
| `rustdesk_hbbs_relay_requests_total{result}` | counter | Relay requests by their outcome: `forwarded` (passed on to the registered peer), `not_found`, `invalid_uuid`. |
| `rustdesk_hbbs_online_requests_total` | counter | Online‑status lookups received on the NAT type test port, one per request however many peers it asks about. |
| `rustdesk_hbbs_peers_online` | gauge | Number of peers whose last registration is within the registration timeout (30 s): the peers the online‑status query reports as online. The server's own keep‑alive peer is not counted. Resampled once per second, so a registration or a timeout shows up within one second. No labels. |
| `rustdesk_build_info{version}` | gauge | Constant `1`, label: version only. |

`version` and the fixed‑value `result` are the only labels: no label carries a
peer ID, an IP address or key material. Counters reset to `0` when `hbbs`
restarts.

---

## `hbbr` — relay server

| Variable | CLI flag | Default | Description |
|---|---|---|---|
| `KEY` | `-k`, `--key` | *(empty)* | The empty default intentionally disables relay key validation, avoiding key-pair setup and mismatch failures. To enable relay key validation, use the same non-empty key as `hbbs`; `-` / `_` have the same behavior and load or generate a key pair. An empty key allows clients without a matching key to use the relay, so choose this tradeoff deliberately on an exposed server. |
| `BIND` | `-b`, `--bind` | all interfaces | **Available since 1.1.17.** Local IPv4 or IPv6 address on which the relay TCP and WebSocket listeners bind. Supported by `.env` and the inherited environment; `hbbr` does not support `--config`. |
| `PORT` | `-p`, `--port` | `21117` | Relay listening port. `hbbr` also binds `PORT+2` for WebSocket relay, so it must be between 3 and 65533; any other value is refused at start‑up, matching `hbbs`. **Note:** when set via the `PORT` env var (not `-p`), `hbbr` listens on `PORT + 1`, so a shared `PORT=21116` makes `hbbs`=21116 and `hbbr`=21117. Because of that shift, an env value above `65532` is refused at start‑up, and a value that is not a positive number or whose `PORT + 1` shift would overflow falls back to the default `21117`. |

### Relay bandwidth / QoS

These have no CLI flag and can also be changed through the `hbbr`
[loopback console](#runtime-console) (`tb`, `sb`, `ls`, `dt`, `t`, …; send `h`
for help).

| Variable | Default | Unit | Description |
|---|---|---|---|
| `SINGLE_BANDWIDTH` | `128` | Mb/s | Normal maximum bandwidth for each relay connection. |
| `TOTAL_BANDWIDTH` | `1024` | Mb/s | Aggregate bandwidth cap shared by all relay connections. |
| `LIMIT_SPEED` | `32` | Mb/s | Per-connection cap applied after a connection is downgraded, and to IPs in `blacklist.txt`. |
| `DOWNGRADE_THRESHOLD` | `0.66` | ratio (0–1) | Fraction of `SINGLE_BANDWIDTH` that a connection's lifetime-average throughput must exceed to trigger downgrade. |
| `DOWNGRADE_START_CHECK` | `1800` | seconds | Delay before a connection becomes eligible for the lifetime-average downgrade check. |

Downgrade is decided independently for each connection; it does **not** check
aggregate relay congestion. After `DOWNGRADE_START_CHECK`, a connection is
capped to `LIMIT_SPEED` once its average throughput since it started exceeds
`SINGLE_BANDWIDTH * DOWNGRADE_THRESHOLD`. A lone transfer can therefore be
downgraded even when the relay is otherwise idle. `TOTAL_BANDWIDTH` is a
separate aggregate cap.

These may also be placed in `.env` using the uppercase spellings shown above
(e.g. `SINGLE_BANDWIDTH=256`).

### Relay guardrails (quota, history, metrics, audit sink)

These knobs are read once at start‑up; an invalid or out‑of‑range value falls
back to the documented default with one `warn` line. They have no CLI flag and
cannot be changed at runtime except where noted.

| Variable | Default | Description |
|---|---|---|
| `MAX_SESSIONS_PER_ID` | `0` | Concurrent relay‑pair cap per announced client ID (`0..=65535`). `0` disables the quota gate and keeps upstream behaviour. The cap gates new pair‑ups only — lowering it never cuts live sessions. A pair leg that announces an over‑512‑byte ID is refused (counted denial). A leg that announces no ID at all — the first‑party controlled leg does exactly that — is no quota key: it neither counts nor refuses the pair. |
| `MAX_WAITING_LEGS` | `0` | Concurrent cap on the legs that wait for their counterpart (`0..=65535`). `0` disables the cap and keeps upstream behaviour. A leg that arrives while the cap is reached is closed at once and counted (`denied_total{reason="wait_cap"}`). The cap counts the legs parked in the relay, not the connections that have not sent a relay request yet; it can also be changed at runtime with the `waitcap` console command. |
| `HISTORY_CAPACITY` | `512` | Number of finished sessions kept in the in‑memory history ring (`0..=65535`). `0` disables recording. The ring is memory‑only and resets on restart. |
| `METRICS_PORT` | `21120` | Port of the read‑only metrics listener. `0` disables the listener regardless of `METRICS_BIND`. An unparseable or out‑of‑range value falls back to `21120`. |
| `METRICS_BIND` | `127.0.0.1` | Bind address of the metrics listener. The default keeps it loopback‑only; widening it is an explicit operator decision — put a reverse proxy with authentication in front. An unparseable value falls back to loopback. |
| `HEALTH_PORT` | `21122` | Port of the read‑only health listener, which serves `GET /healthz` and `GET /readyz`. `0` disables the listener regardless of `HEALTH_BIND`. An unparseable or out‑of‑range value falls back to `21122`. The listener is independent of the metrics listener: switching the metrics off keeps the health routes reachable. |
| `HEALTH_BIND` | `127.0.0.1` | Bind address of the health listener. The default keeps it loopback‑only; widening it publishes two fixed strings and nothing else — no counters, no identifiers. An unparseable value falls back to loopback. |
| `AUDIT_SINK_FILE` | *(unset)* | Path of the JSONL audit file. Unset or empty keeps the relay memory‑only (upstream behaviour). One JSON object per finished session is appended; a created file gets owner‑only permissions (0600). Rotation works by a plain move/delete while running — the next record recreates the file. Relative paths resolve against the working directory. |
| `AUDIT_SINK_REDACT` | `on` | Redaction policy for the audit file: `on` (default) writes `<redacted>` for both leg addresses (IPs are personal data); `off` writes the clear addresses — an explicit operator decision, the file then carries IPs indefinitely, erasure is deleting the file. Any other value falls back to `on` with one `warn`. Setting it without `AUDIT_SINK_FILE` logs a `warn` (the sink stays disabled). |

### The audit sink file

When `AUDIT_SINK_FILE` is set, `hbbr` appends one JSON line per **finished**
session (denials are not recorded — they live in the metrics `denied_total`
counter and the rate‑limited warn lines). One relay instance = one file: do
not point two relays at the same path (append ordering is per‑instance).

```json
{"ts":1766310000,"uuid":"a1b2c3","a":"<redacted>","b":"<redacted>","id_a":"112233445","id_b":"556677889","duration_secs":12,"bytes":48311,"reason":"closed","superseded":false}
```

* `ts` — Unix seconds of the teardown moment. `uuid` — the client‑chosen pair
  id. `a`/`b` — the two leg addresses (`a` = pairing leg, `b` = parked leg),
  redacted by default. `id_a`/`id_b` — the two announced client IDs (kept in
  clear text: they are the operational identity the loopback console shows
  as well; JSON‑escaped so a crafted id cannot forge lines). `duration_secs`
  — session duration. `bytes` — total relayed volume. `reason` — `closed`,
  `killed` or `error`. `superseded` — `false` on every line the relay writes
  today: the park-time pair-id gate refuses a pair announcing the id of a
  live session, so a registry entry is never replaced. The field stays in
  the contract as a defense-in-depth flag; a teardown that still finds a
  foreign entry under its id records `true` instead of vanishing, because a
  persistent trail must not be
  selectively erasable by a pair‑id‑reuse race.
* Erasure: `history clear` wipes only the memory ring — **it does not touch
  the file**. Erasing persisted history means deleting the file (or applying
  a retention policy in a post‑processing pipeline). The file carries
  announced IDs (device identifiers) even when addresses are redacted, so
  treat it as personal data with an operator‑owned retention policy. A built‑in
  TTL/rotation knob is a reserved hook, not implemented in V1.
* Denials (quota/drain/in_use) are not audit‑file records; they are observable via
  `rustdesk_relay_sessions_denied_total` and the warn lines.

The metrics listener serves `GET /metrics` in Prometheus text format 0.0.4
(`Content-Type: text/plain; version=0.0.4`). Every other method or path gets a
`404`, one request per connection. If the port is already in use the relay
keeps serving without metrics and logs one `warn`.

### The health listener (hbbs and hbbr)

Both binaries serve two fixed routes on a listener of their own:

| Route | Answer | Meaning |
|---|---|---|
| `GET /healthz` | `200` + `ok` | The process serves. It answers while the relay drains — a draining relay still relays the sessions it has. |
| `GET /readyz` | `200` + `ready` | The server accepts new work. `hbbr` answers `503` + `not ready` while it drains (no new pairs, no new waiting legs); `hbbs` has no drain mode and is always ready. |

Every other method or path gets a `404`, one request per connection, the same
hardening as the metrics listener (2 KiB request head, 10 s read deadline, at
most 8 concurrent connections). The listener binds loopback by default; a wider
bind publishes two fixed strings and nothing else — no counters, no addresses,
no identifiers — so it can be opened to a kubelet probe without exposing the
metrics exposition.

> **Shared pod:** `hbbs` and `hbbr` in one pod share one readiness. A `503`
> from `hbbr`'s `/readyz` therefore takes `hbbs` out of the rotation as well.
> Use `/healthz` for the probe, or run the two servers in separate pods.

### WebSocket keepalive (hbbs and hbbr)

Both binaries apply the same three knobs to their WebSocket listeners (`hbbs`
`PORT+2`, `hbbr` `PORT+2`). They are read once at start-up; an unparseable,
zero or out-of-range value falls back to the documented default with one `warn`
line. The start-up log names the three values in force, so a value that fell
back to the default is visible there too.

| Variable | Default | Accepted range | Description |
|---|---|---|---|
| `WS_HANDSHAKE_TIMEOUT_MS` | `30000` | `100..=300000` | Deadline for completing the WebSocket upgrade. A connection that never upgrades is closed after this, which keeps the slowloris guard in front of the handshake. |
| `WS_PING_INTERVAL_MS` | `15000` | `100..=60000` | How often an idle post-handshake WebSocket leg is probed with a ping. The upper bound keeps the silence deadline (twice the interval) inside its own range — an unbounded interval would silently switch the half-open cleanup off. |
| `WS_SILENCE_TIMEOUT_MS` | `30000` | `100..=300000` | A post-handshake WebSocket leg that sends nothing at all — not even a pong — for this long is closed. Any inbound frame, control frames included, resets the window. A value below twice `WS_PING_INTERVAL_MS` is raised to it. |

An idle but alive leg is no longer closed after 30s
([#704](https://github.com/rustdesk/rustdesk-server/issues/704)): it is pinged
instead, so a client that answers the probes stays connected as long as it
wants. A leg that stops answering is still dropped after
`WS_SILENCE_TIMEOUT_MS`, so half-open connections do not pile up. Raw TCP legs
keep their existing read deadlines, and a relay session still ends after 30s
without traffic on either leg.

A reverse proxy in front of the WebSocket port must not close idle connections
before the server does (nginx: `proxy_read_timeout`); the server's pings keep
such a proxy's own idle timer alive.

### Blocklists / blacklists (files, not env vars)

`hbbr` reads two optional files from its working directory at start‑up:

* **`blacklist.txt`** — IPs that are **bandwidth‑limited** (one IP per line;
  anything after the first space on a line is ignored).
* **`blocklist.txt`** — IPs that are **refused** outright.

Both can also be edited live through the `hbbr` loopback console (`ba`/`br`,
`Ba`/`Br`).

### Runtime console

The runtime consoles are TCP command transports built into the services; they
are not `rustdesk-utils` commands or interactive standard-input consoles. A
connection from a loopback address is treated as a single console command:

```bash
# hbbs: toggle forced relay on PORT-1 (21115 by default); answers with the new
# state and accepts only Y or N
printf 'always-use-relay Y' | nc 127.0.0.1 21115

# hbbr: list commands on its relay PORT (21117 by default)
printf 'h' | nc 127.0.0.1 21117
```

`always-use-relay` only flips the flag — it never changes the relay list; use
`relay-servers <hosts>` for that. Any other argument is rejected and the flag
keeps its value.

`hbbr` also answers `sessions` (short `s`) with the live relay view: one line
per active session with its pair id, both leg addresses, the duration,
transferred volume and current speed, followed by unpaired legs that are still
waiting for their partner (`<uuid>: waiting from <address>`). `usage` only
reports sessions once they have finished, so `sessions` is the command for
"what is relaying right now".

`kill <uuid>` (short `k`) closes that session without restarting the relay: a
paired session is torn down on both legs, a leg that is still waiting is
dropped. It answers `true` when the pair id was found and `false` otherwise,
so an unknown id is not mistaken for a successful action.

The Wave 5 guardrails follow the same "bare command queries, argument sets"
grammar and always answer with the current state, including for invalid
arguments:

* `quota` (short `q`) — prints `cap: <n>` followed by the top 20 client IDs by
  live pair count (`<id>: <n>`). `quota <n>` sets the cap live (`0..=65535`);
  `0` disables it. Lowering the cap never terminates running sessions.
* `drain` (short `d`) — prints `DRAINING: on` or `DRAINING: off`. `drain on`
  stops new waiting legs and new pair‑ups while live sessions keep relaying;
  `drain off` restores pairing. The flag is process‑local and resets on
  restart.
* `history` (short `hy`) — prints the last 20 finished sessions, newest first,
  as `<uuid>: <a> <-> <b>, <n>s <x.xx>MB, <reason>, <id_a> <-> <id_b>` where
  the reason is `closed`, `killed` or `error`. `history <n>` changes the row
  count, `history clear` wipes the ring (`cleared`).
* `waitcap` (short `wc`) — prints `waiting cap: <n>` and `waiting legs: <n>`,
  the cap on the legs that wait for their counterpart and how many wait under
  it. `waitcap <n>` sets the cap live (`0..=65535`); `0` disables it. A leg
  that arrives while the cap is reached is closed and counted in
  `denied_total{reason="wait_cap"}`.

Use the corresponding configured ports if you changed `PORT`.

---

## Database

At runtime the database location comes from **`DB_URL`** (default
`./db_v2.sqlite3`). If unset, `hbbs` creates the SQLite file in its working
directory.

> **Do not confuse `DB_URL` with `DATABASE_URL`.** The `DATABASE_URL` entry in
> the repository's `.env` is used **only at compile time** by `sqlx` to check SQL
> queries; it is **not** read by the running server. Setting `DATABASE_URL` on a
> running server has no effect — use `DB_URL`.

---

## Logging

Both binaries use `flexi_logger`, which honours the standard **`RUST_LOG`**
environment variable (default level `info`). Set it in the process environment
before launching the binary. A value in `.env` or `hbbs`'s `--config` file is
loaded too late and has no effect on logging.

```bash
RUST_LOG=debug hbbs
```

---

## Keys and encryption

The `KEY` / `-k` value can be:

* a **public key** string — clients must present the matching key;
* a **base64‑encoded 64‑byte secret key** — the server derives the public key
  from it;
* **`-` or `_`** — the server loads a key pair from the working directory or
  generates one on first start, writing `id_ed25519` (private) and
  `id_ed25519.pub` (public);
* **empty** — key validation is disabled. `hbbs` still loads or generates key
  files for signing but deliberately leaves its active validation key empty;
  `hbbr` neither loads nor generates a key. Both services then accept clients
  without validating a key. This is the intentional `hbbr` default; use a
  non-empty value when relay key validation is required.

`hbbs` defaults to `-`, so it already loads or generates a key pair without an
explicit `-k _`. `hbbr` intentionally defaults to an empty key to avoid
key-pair setup and mismatch failures. Leave it empty for the default mode
without key validation. To enable relay key validation, give it the same
non-empty key as `hbbs`; both services can reuse key material from a shared
working directory. The `_` value is not a stricter mode than `-` in the current
implementation.

To supply your own key pair, place `id_ed25519` and `id_ed25519.pub` in the
process's **current working directory** before first start. That directory may
differ from the directory containing the executable. For the supervisor Docker
image, the working directory is `/data`.

---

## Docker image variables

The supervisor image (`rustdesk/rustdesk-server-s6`) starts both binaries with
s6 and adds a few convenience variables handled by its service scripts, **not**
by `hbbs`/`hbbr` directly:

| Variable | Default | Description |
|---|---|---|
| `RELAY` | `relay.example.com` | Passed to `hbbs` as `-r $RELAY` (your public address). |
| `ENCRYPTED_ONLY` | `0` | `1` adds `-k _` to both servers. This is redundant for `hbbs`, whose default is `-`, and opts `hbbr` into key validation instead of its intentional empty default. |
| `KEY_PUB` | *(unset)* | If set, written to `/data/id_ed25519.pub` on first start. |
| `KEY_PRIV` | *(unset)* | If set, written to `/data/id_ed25519` on first start. Provide **both** `KEY_PUB` and `KEY_PRIV`, or neither. |

Any variable from the tables above can also be passed straight through the
container's environment (e.g. `-e ALWAYS_USE_RELAY=Y`, `-e RUST_LOG=debug`).

The classic scratch image (`rustdesk/rustdesk-server`) contains only the
binaries and does **not** implement `RELAY`, `ENCRYPTED_ONLY`, `KEY_PUB`, or
`KEY_PRIV`; those variables are ignored by that image.

---

## Examples

### Command line — non-standard ports

```bash
# Tell clients where the relay listens because it is not using port 21117.
hbbs -p 22116 -r rustdesk.example.com:22117
hbbr -p 22117
```

### `.env` file (working directory)

```ini
# Non-standard ports shared by both binaries; hbbr listens on PORT+1.
relay-servers=rustdesk.example.com:22117
PORT=22116
```

### docker-compose

```yaml
services:
  rustdesk-server:
    image: rustdesk/rustdesk-server-s6:latest
    environment:
      - RELAY=rustdesk.example.com:21117
      - ALWAYS_USE_RELAY=Y
      - RUST_LOG=info
      - SINGLE_BANDWIDTH=256
    ports:
      - "21115:21115"
      - "21116:21116"
      - "21116:21116/udp"
      - "21117:21117"
      - "21118:21118"
      - "21119:21119"
    volumes: ["./data:/data"]
    restart: unless-stopped
```

### systemd

```ini
[Service]
Environment=ALWAYS_USE_RELAY=Y
Environment=RUST_LOG=info
ExecStart=/usr/bin/hbbs
```

---

## Port reference

| Port | Proto | Server | Purpose |
|---|---|---|---|
| 21115 | TCP | hbbs | NAT type test (`PORT-1`) |
| 21116 | TCP + UDP | hbbs | ID registration / rendezvous / hole punching (`PORT`) |
| 21117 | TCP | hbbr | Relay (`hbbr PORT`) |
| 21118 | TCP | hbbs | WebSocket rendezvous (`PORT+2`) |
| 21119 | TCP | hbbr | WebSocket relay (`hbbr PORT+2`) |
| 21120 | TCP | hbbr | Metrics (`METRICS_PORT`), loopback only by default — no firewall opening needed |
| 21121 | TCP | hbbs | Metrics (`HBBS_METRICS_PORT`), loopback only by default — no firewall opening needed |
| 21122 | TCP | hbbr | Health (`HEALTH_PORT`), loopback only by default — no firewall opening needed |
| 21123 | TCP | hbbs | Health (`HBBS_HEALTH_PORT`), loopback only by default — no firewall opening needed |

Ports 21118/21119 are only needed for the web client; you can omit them
otherwise.
