# Release Checklist

Steps to verify before tagging a release or shipping a server build.
Run every check locally; none of them require a live deployment.

## Version & Changelog

- [ ] Version fields updated (`Cargo.toml`; `src/version.rs` is generated at build time).
- [ ] `CHANGELOG.md` has a section for the release version.

## Verification

- [ ] `cargo test` green (unit tests plus integration tests that run the real `hbbs`/`hbbr` binaries).
- [ ] `cargo build --release` succeeds.

## Commit Hygiene

- [ ] The release range (`git log <last-tag>..HEAD`) contains no secrets,
      no absolute local paths (no home directories, no Windows drive
      letters), no private or LAN IP addresses, and no agent/AI attribution
      trailers (co-author lines, session links).
- [ ] Only intentional files are tracked: `test.sqlite3*` and other local
      artifacts stay untracked.

## Images & Deployment Artifacts

- [ ] Docker images build: `docker/Dockerfile` (s6-based, ships a
      `HEALTHCHECK` via `docker/healthcheck.sh`) and `docker-classic/Dockerfile`
      (plain image, no healthcheck — document this if you use it).
- [ ] `docker-compose.yml` and `kubernetes/example.yaml` reference the
      intended image tag, not a stale one.
- [ ] Kubernetes example: liveness/readiness probes match the released
      listen ports (`hbbs` 21116/tcp, `hbbr` 21117/tcp).
- [ ] `systemd/` unit files reviewed if service definitions changed.

## Documentation

- [ ] README and `docs/environment-variables.md` match shipped behavior
      (flags, environment variables, ports).

## After the Release

- [ ] Tag the release commit and attach built artifacts.
- [ ] Track the upstream pull requests carrying these changes
      (rustdesk/rustdesk-server #758, #764, #765) through review until they
      are merged or superseded.
