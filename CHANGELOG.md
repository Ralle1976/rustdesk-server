# Changelog

All notable changes of this fork on top of the upstream RustDesk server are
documented here, newest first.

## [Unreleased]

### Security

- Update rustls to 0.23.48 and replace the pinned reqwest fork with
  reqwest 0.12.28, closing the RUSTSEC-2026 advisories in the TLS stack
  (upstream PR #761).

### Fixed

- hbbs: `ALWAYS_USE_RELAY` is no longer defeated by the same-intranet shortcut.
  Peers behind the same public IP or on the same LAN were answered with
  `FetchLocalAddr` and connected directly, so a forced-relay deployment never
  saw a relay session. Such peers now take the normal punch-hole path with the
  forced-relay NAT type, and the runtime `always-use-relay` toggle applies
  without a restart (upstream issue #677).
- hbbs: the `always-use-relay` runtime console command no longer replaces the
  configured relay list with its own toggle argument. Every client was pointed
  at a relay literally named `Y` after the documented
  `printf 'always-use-relay Y' | nc 127.0.0.1 21115`; the command now only
  flips the flag, reports the new state, and rejects anything but `Y`/`N`
  without changing it.
- hbbs: reject a `PORT` outside `3..=65533` instead of truncating it to a
  wrapped `u16`, which silently served a different port than the one given.
- hbbr: reject a `PORT` outside `3..=65533` instead of overflowing on the derived
  websocket port `PORT+2`, which panicked in a debug build and wrapped to a
  privileged port in a release build. The accepted range now matches `hbbs`,
  which also refuses low ports that leave nothing sane to bind. An invalid or
  overflowing `PORT` environment value falls back to the default relay port
  instead of panicking on `PORT + 1`.
- hbbs: answer `RegisterPk` with an explicit response instead of dropping
  invalid requests silently, so clients see a definite rejection.
- hbbs: persist a peer registration before publishing the cached peer. A
  failed database write now surfaces as `SERVER_ERROR`, and an identical
  retry stays retryable instead of being acknowledged while nothing was
  persisted.
- hbbs: the DNS-free server-address validator accepts zero-padded ports
  (`…:080`) and bracketed IPv6 endpoints with a numeric scope id
  (`[fe80::1%3]:21117`) again; only a numeric zero port is rejected.
- hbbr: bound paired framed relay legs to the same 64 MiB session limit a
  websocket leg has, so an oversized frame is refused on its header instead
  of consuming unbounded memory (upstream issue #712).

### Added

- Integration tests that run the real `hbbs` and `hbbr` binaries: explicit
  `RegisterPk` responses including storage-failure retry semantics, relay
  frame survival under malformed input, the session bound on paired relay
  legs, the `always-use-relay` console command leaving the relay list
  untouched, and forced relay routing same-public-IP peers through a punch
  hole instead of the local-address shortcut.
- Liveness and readiness probes for `hbbs` (port 21116) and `hbbr`
  (port 21117) in the Kubernetes example deployment.
- hbbr: a `sessions` (`s`) command on the loopback console that lists the
  live relay view — active sessions with pair id, both leg addresses,
  duration, transferred volume and current speed, plus unpaired legs still
  waiting for their partner. `usage` only reports sessions once they have
  finished, so there was no way to see what is relaying right now.
- hbbr: a `kill` (`k`) command on the loopback console that closes the relay
  session with the given pair id without restarting the relay. A paired
  session is signalled and torn down on both legs; a leg that is still waiting
  is dropped. The command answers `true`/`false`, so an unknown pair id is
  reported instead of silently ignored.

### Changed

- `src/common.rs` is split into `common/{addr,args,keys,listen,updates}.rs`
  behind the existing `crate::common::*` re-exports; no behaviour change.
- The integration tests share one port reservation helper that scans outside
  the Windows ephemeral range, where WinNAT/Hyper-V reserve blocks that refuse
  a UDP bind, and they capture the spawned server's output so a failed start
  reports the server's own log.
