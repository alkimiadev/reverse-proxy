---
id: ops/dep-security-bumps
name: Land security-relevant dependency bumps (rustls, tokio, serde_json, tracing-subscriber, anyhow)
status: pending
depends_on: []
scope: narrow
risk: medium
impact: phase
level: implementation
---

## Description

Land the advisory-driven exact-pin bumps from [review #012](../../../docs/reviews/012-dependency-staleness-and-rustsec-audit.md)
(C1, C2, W1, W2) as one focused maintenance commit. Every dependency is
exactly-pinned (`=x.y.z`), so bumps are explicit Cargo.toml edits plus a
`Cargo.lock` refresh.

Target pins (verify latest-in-line at execution time; must be ≥ the versions
listed):

| Crate | From | To | Rationale |
|---|---|---|---|
| `rustls` | =0.23.28 | =0.23.49 (≥0.23.46) | RUSTSEC-2026-0285, -0346, -0348, -0349 (4 advisories, 2 MODERATE; edge TLS terminator) |
| `tokio` | =1.45.1 | ≥1.53.3 (latest stable in-line) | RUSTSEC-2026-0386 AsyncFd I/O-safety |
| `serde_json` | =1.0.140 | ≥1.0.157 | RUSTSEC-2026-0650, -0649, -0659 |
| `tracing-subscriber` | =0.3.19 | ≥0.3.20 (latest 0.3.x) | RUSTSEC-2025-0055 ANSI injection |
| `anyhow` | =1.0.102 | ≥1.0.103 (latest 1.0.x) | RUSTSEC-2026-0190 |

Companion pins riding the rustls bump if `cargo update` requires them:
`tokio-rustls`, `hyper-rustls`, `hyper`, `hyper-util` — bump only as needed
to stay compatible; the full same-line sweep is the separate task
`ops/dep-maintenance-bumps`.

Do NOT bump the deferred breaking tier in this task: rustls-acme 0.13+,
reqwest 0.13, rcgen 0.14, rand 0.10, sha2 0.11, signal-hook 0.4, toml 1.x,
sd-notify 0.5 (see review #012 S1 — no advisory pressure, breaking 0.x minor).

## Acceptance Criteria

- [ ] `Cargo.toml` pins updated to the versions in the table (or newer within the same line)
- [ ] `cargo tree -i rustls` shows 0.23.49+ across the whole graph (tokio-rustls, hyper-rustls, rustls-acme all consistent)
- [ ] `cargo audit` reports no open advisories against the new lock (previously: 10 findings)
- [ ] `cargo test` passes (unit + integration)
- [ ] `cargo clippy` clean
- [ ] `cargo build --release` succeeds
- [ ] Deferred 0.x-minor tier left untouched
- [ ] AGENTS.md gains a short "Dependency hygiene" note: run `cargo audit` + version-staleness check at each review pass (review #012 S2)

## References

- docs/reviews/012-dependency-staleness-and-rustsec-audit.md — C1, C2, W1, W2, S1 (deferred tier), S2
- RUSTSEC advisory database (https://rustsec.org)

## Notes

> To be filled by implementation agent

## Summary

> To be filled on completion
