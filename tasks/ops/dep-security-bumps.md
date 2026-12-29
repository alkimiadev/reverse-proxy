---
id: ops/dep-security-bumps
name: Land security-relevant dependency bumps (rustls, tokio, serde_json, tracing-subscriber, anyhow)
status: completed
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

- Latest-in-line verified at execution time via `cargo search` + `cargo
  update` resolution: rustls 0.24 exists only as pre-release (0.24.0-dev.x),
  so 0.23.49 is the latest stable in-line; tokio 1.55.1, serde_json 1.0.157,
  tracing-subscriber 0.3.24, anyhow 1.0.105 are latest stable.
- Companion pins `tokio-rustls` (0.26.2), `hyper-rustls` (0.27.9), `hyper`
  (1.6.0), `hyper-util` (0.1.17) needed no Cargo.toml bumps — after the lock
  refresh they resolve against rustls 0.23.49 consistently (single rustls
  node graph-wide, confirmed with `cargo tree -i rustls`).
- Extra companion bump forced by resolution: `tracing` =0.1.41 → =0.1.45
  (tracing-subscriber 0.3.24 requires tracing ≥0.1.43; 0.1.45 is latest
  in-line, listed as a safe same-line update in review #012 S1).
- W3 rustls-pemfile migration landed with the C1 bump as the review
  recommended: `rustls_pemfile::certs/private_key` replaced with the
  `rustls-pki-types` 1.12 `PemObject` API (`CertificateDer::pem_file_iter`,
  `PrivateKeyDer::from_pem_file`) in `src/tls/config.rs`; rustls-pemfile
  removed from Cargo.toml and graph. Clears RUSTSEC-2025-0134.
- rustls 0.23.49 deprecates `ClientConfig::builder()`/`ServerConfig
  ::builder()`; call sites updated (`ClientConfig::builder_with_provider
  (…).with_safe_default_protocol_versions()`) in `src/proxy/handler.rs`
  (client), `src/server.rs` and `tests/integration_test.rs` (test TLS
  setups). `create_https_client()` now returns `anyhow::Result` to surface
  protocol-version selection errors.
- `cargo audit` initially reported 3 vulnerabilities + 5 warnings against the
  new lock; fixed by lock-only semver-compatible updates: h2 0.4.14→0.4.21
  (RUSTSEC-2026-0258), url 2.5.8→2.5.9 (RUSTSEC-2026-0592), webpki-roots
  1.0.7→1.0.12 (RUSTSEC-2026-0381), event-listener 5.4.1→5.4.2 (RUSTSEC-2026
  -0221), rustix 1.1.4→1.1.7 (RUSTSEC-2026-0486), pin-project-lite 0.2.17
  (yanked)→0.2.19. Remaining unmaintained advisory: chrono (only via
  rustls-acme 0.12, deferred breaking tier) — ignored with a reason in
  `.cargo/audit.toml` until the rustls-acme 0.13+ window.
- One pre-existing clippy `useless_conversion` warning (`src/main.rs:236`)
  surfaced during verification; removed the redundant `.into_iter()` to keep
  clippy clean as required by acceptance.

## Summary

Landed the advisory-driven exact-pin bumps in one commit: rustls =0.23.28 →
=0.23.49 (clears RUSTSEC-2026-0285, -0346, -0348, -0349), tokio =1.45.1 →
=1.55.1 (RUSTSEC-2026-0386), serde_json =1.0.140 → =1.0.157 (RUSTSEC-2026
-0650, -0649, -0659), tracing-subscriber =0.3.19 → =0.3.24 (RUSTSEC-2025
-0055), anyhow =1.0.102 → =1.0.105 (RUSTSEC-2026-0190), plus tracing =0.1.41
→ =0.1.45 (forced companion). Cargo.lock refreshed with semver-compatible
lock-only fixes for h2, url, webpki-roots, event-listener, rustix,
pin-project-lite. rustls-pemfile removed via the pki-types PEM migration
(review #012 W3). Deferred breaking tier (rustls-acme, reqwest, rcgen, rand,
sha2, signal-hook, toml, sd-notify) untouched.

Verification: `cargo tree -i rustls` shows a single rustls 0.23.49 node
graph-wide (tokio-rustls, hyper-rustls, rustls-acme all consistent);
`cargo audit` exits 0 with no findings (was 10 findings at baseline);
`cargo test` green (254 unit + 45 integration passed, 0 failed);
`cargo clippy --all-targets` 0 warnings; `cargo build --release` succeeds.
AGENTS.md gained a "Dependency hygiene" note mandating `cargo update
--dry-run` + `cargo audit` at each review pass (review #012 S2).
