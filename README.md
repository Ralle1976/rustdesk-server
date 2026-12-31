# RustDesk Server Program

[![build](https://github.com/rustdesk/rustdesk-server/actions/workflows/build.yaml/badge.svg)](https://github.com/rustdesk/rustdesk-server/actions/workflows/build.yaml)

[**Download**](https://github.com/rustdesk/rustdesk-server/releases)

[**Manual**](https://rustdesk.com/docs/en/self-host/)

[**Configuration & environment variables**](docs/environment-variables.md)

[**FAQ**](https://github.com/rustdesk/rustdesk/wiki/FAQ)

[**How to migrate OSS to Pro**](https://rustdesk.com/docs/en/self-host/rustdesk-server-pro/installscript/#convert-from-open-source)

Self-host your own RustDesk server, it is free and open source.

> [!IMPORTANT]
> **Need more features?** [RustDesk Server Pro](https://rustdesk.com/pricing.html) might suit you better.
>
> **Want to develop your own server?** Start with [rustdesk-server-demo](https://github.com/rustdesk/rustdesk-server-demo), a simpler starting point than this repository.

## What this fork adds

An operator surface for `hbbr` and `hbbs` on loopback text consoles — no web
frontend, no extra service:

| Where | Command / knob | What it does |
|---|---|---|
| `hbbr` console | `sessions` (`s`) | live sessions and waiting legs |
| `hbbr` console | `kill <pair id>` (`k`) | closes one session from the operator side |
| `hbbr` console | `quota [pairs-per-id]` (`q`), `MAX_SESSIONS_PER_ID` | caps concurrent pairs per announced client ID |
| `hbbr` console | `drain [on\|off]` (`d`) | maintenance mode: no new legs, no new pairs |
| `hbbr` console | `history [n\|clear]` (`hy`) | finished sessions, bounded ring |
| `hbbr` console | `waitcap [legs]` (`wc`), `MAX_WAITING_LEGS` | caps the legs that wait for their counterpart |
| `hbbr` | `GET /metrics` (port 21120) | `rustdesk_relay_*` gauges and counters |
| `hbbr` | `AUDIT_SINK_FILE` | one JSON line per finished relay session |
| `hbbs` console | `aur Y\|N` (`always-use-relay`) | forces relay mode at runtime |
| `hbbs` | `GET /metrics` (port 21121) | `rustdesk_hbbs_*` gauges and counters |
| `hbbr`, `hbbs` | `GET /healthz`, `GET /readyz` (ports 21122/21123) | liveness and readiness for probes and orchestrators |

The relay console shares the relay port on loopback
(`printf 'sessions' | nc 127.0.0.1 21117`); the `hbbs` console listens one
port below `PORT`. Both metrics listeners and both health listeners are
loopback-only by default.
A second pair announcing the pair id of a live session is refused
(`rustdesk_relay_sessions_denied_total{reason="in_use"}`), and a console
token that is no command answers `unknown command: <token>` instead of
nothing. Behaviour changes on top of upstream are listed in
`CHANGELOG.md`; the contracts live in `DESIGN.md` and `docs/SPEC_WALL.md`.

## How to build manually

```bash
cargo build --release
```

Three executables will be generated in target/release.

- hbbs - RustDesk ID/Rendezvous server
- hbbr - RustDesk relay server
- rustdesk-utils - RustDesk CLI utilities

You can find updated binaries on the [Releases](https://github.com/rustdesk/rustdesk-server/releases) page.

## Configuration

`hbbs` and `hbbr` can be configured with command-line flags, environment
variables, or an `.env` / config file. Run `hbbs --help` or `hbbr --help` to see
the available flags.

The most common options:

| Option | Flag | Env var | Applies to | Purpose |
| --- | --- | --- | --- | --- |
| Key | `-k` | `KEY` | hbbs, hbbr | `hbbs` loads/generates one by default |
| Bind address | `-b` | `BIND` | hbbs, hbbr | Local IP address to listen on (default: all interfaces; requires 1.1.17+) |
| Port | `-p` | `PORT` | hbbs, hbbr | Listening port (hbbs `21116`, hbbr `21117`) |
| Relay servers | `-r` | `RELAY-SERVERS` | hbbs | Override when the relay uses a different address or a non-standard port |
| Force relay | — | `ALWAYS_USE_RELAY` | hbbs | `Y` disables direct connections |
| Log level | — | `RUST_LOG` | hbbs, hbbr | e.g. `debug` (default `info`) |

See **[docs/environment-variables.md](docs/environment-variables.md)** for the
full list of variables, the file/flag/env precedence rules, database and relay
bandwidth tuning, Docker image variables, and examples.

## Installation

Please follow this [doc](https://rustdesk.com/docs/en/self-host/rustdesk-server-oss/)
