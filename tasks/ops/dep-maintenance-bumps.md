---
id: ops/dep-maintenance-bumps
name: Same-line dependency refresh (hyper stack, tower, clap, et al.)
status: pending
depends_on: [ops/dep-security-bumps, tls/pemfile-migration]
scope: narrow
risk: low
impact: phase
level: implementation
---

## Description

Second maintenance commit of [review #012 S1](../../../docs/reviews/012-dependency-staleness-and-rustsec-audit.md):
refresh the safe same-line (patch/minor-within-line) staleness after the
security bumps and the pemfile migration have settled the Cargo graph.
Nothing here is advisory-driven; it exists so staleness doesn't accumulate
between review passes.

Target pins (verify latest-in-line at execution time):

- `hyper` =1.6.0 → latest 1.x (≈1.13.x)
- `hyper-util` =0.1.17 → latest 0.1.x
- `http-body` / `http-body-util` → latest 1.x-line
- `hyper-rustls` =0.27.9 → latest 0.27.x
- `tokio-rustls` =0.26.2 → latest 0.26.x
- `rustls-native-certs` =0.8.1 → latest 0.8.x
- `rustls-pki-types` → latest 1.x
- `tower` =0.5.2 → latest 0.5.x
- `tracing` =0.1.41 → latest 0.1.x
- `thiserror` =2.0.18 → latest 2.x
- `arc-swap` =1.7.1 → latest 1.x
- `clap` =4.6.1 → latest 4.6.x
- `futures` =0.3.31 → latest 0.3.x
- `serde` =1.0.228 → latest 1.0.x
- dev-deps: `tokio-stream` latest 0.1.x, `reqwest` latest 0.12.x, `tempfile` latest 3.x

Explicitly NOT bumped (breaking 0.x minor tier, deferred per review #012):
`rustls-acme` 0.13–0.16, `reqwest` 0.13, `rcgen` 0.14, `rand` 0.10,
`sha2` 0.11, `signal-hook` 0.4, `toml` 1.x, `sd-notify` 0.5. `axum` 0.8.9
is already latest — leave as-is.

Note: hyper minor bumps between 1.6 → 1.13 are the only ones with real
behavioral surface (client/server conn changes relevant to the websocket
upgrade work in `proxy/ws-h1-upgrade-core`); land this before starting
websocket implementation so the WS work is built against the final hyper
pin. That is why this task depends on the pemfile migration, not just the
security bumps.

## Acceptance Criteria

- [ ] All listed pins moved to latest in-line versions (no deferred-tier crate touched)
- [ ] `cargo test` passes (unit + integration)
- [ ] `cargo clippy` clean
- [ ] `cargo build --release` succeeds
- [ ] `cargo audit` still reports no open advisories

## References

- docs/reviews/012-dependency-staleness-and-rustsec-audit.md — S1
- tasks/ops/dep-security-bumps.md — first commit of the pair

## Notes

> To be filled by implementation agent

## Summary

> To be filled on completion
