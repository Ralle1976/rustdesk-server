# Changelog

All notable changes of this fork on top of the upstream RustDesk server are
documented here, newest first.

## [Unreleased]

### Security

- Update rustls to 0.23.48 and replace the pinned reqwest fork with
  reqwest 0.12.28, closing the RUSTSEC-2026 advisories in the TLS stack
  (upstream PR #761).

### Fixed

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
  frame survival under malformed input, and the session bound on paired
  relay legs.
- Liveness and readiness probes for `hbbs` (port 21116) and `hbbr`
  (port 21117) in the Kubernetes example deployment.
