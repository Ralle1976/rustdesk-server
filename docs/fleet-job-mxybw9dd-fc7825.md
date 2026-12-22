# Fleet job-mxybw9dd-fc7825 — rustdesk-server #757 (domains in RELAY-SERVERS)

- Issue #757 is already fixed on this fork by `e318aab` (DNS-free address validation in `src/common.rs`, later split into `src/common/addr.rs`); no upstream PR and no upstream comment were made.
- This job added the issue-specific regression test `keeps_domain_entries_of_issue_757` in `src/common/addr.rs`.
- Verification ran in a standalone harness that compiles the real `addr.rs` next to the pre-fix implementation from `e318aab^`: 4 passed, 0 failed. The pre-fix code drops `foo.bar.tld:21117` (`relay-servers=[]`), the current code keeps it, and IPv4/IPv6 entries behave identically in both.
- `cargo test` for the `hbbs` crate cannot run on this node: the local Windows rustc crashes while compiling hbbs (already documented in `docs/wave-4-rustdesk-server.md`), and Docker is not available.
