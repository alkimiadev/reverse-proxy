---
id: review/tls-hygiene
name: Review TLS hygiene unit and re-verify external scan movement
status: completed
depends_on: [tls/chain-hygiene, proxy/hsts-middleware, ops/admin-status-cert-expiry, config/acme-domain-site-coverage, tls/adr-ocsp-wontfix]
scope: narrow
risk: low
impact: phase
level: review
---

## Description

Closing review checkpoint for the TLS hygiene unit ([review #013](../../../docs/reviews/013-tls-health-certh-findings.md)):
chain hygiene, HSTS, cert-expiry visibility, ACME-domain validation, and the
OCSP ADR. Verify the unit is coherent and that external scan scores can move.
Production-specific observations belong in the private system repo docs, never
in this repo.

## Acceptance Criteria

- [x] All five unit tasks completed and consistent (no contradictory knobs: chain trimming, HSTS, and validation rules documented coherently in docs/architecture/config.md)
- [x] Chain trimming verified against the production-shaped fixture (leaf + intermediates served, anchors dropped, never silently)
- [x] HSTS behavior verified for: off-by-default, proxy-generated 404/429 carry it, upstream header replaced, redirect/plaintext listeners exempt
- [x] `/admin/status` returns the new cert/renewal fields; renewal-stop path is loud (ERROR + persisted state)
- [x] ACME-domain coverage rule active on startup and reload paths
- [x] OCSP WONTFIX ADR merged and cross-linked; review #013 statuses updated to reflect outcomes (W1 fixed, C1 fixed, W3 mitigated, W4 fixed, W2 wontfix)
- [x] `cargo test`, `cargo clippy`, release build clean
- [x] Rollout note appended to Summary: after deployment, re-run the external TLS scan (review #013 S3) to confirm HSTS + chain improvements register; scan scores tracked externally, not in this repo

## References

- docs/reviews/013-tls-health-certh-findings.md — C1, W1–W4, S3
- docs/reviews/012-dependency-staleness-and-rustsec-audit.md — pemfile-migration coordination note

## Notes

> To be filled by implementation agent

## Summary

> Review checkpoint completed 2026-12-29 (branch `task/tls-hygiene-review`).

All five unit tasks landed on main and verify coherently:

- **tls/chain-hygiene** (W1, merged df6ff88/e8b9c1b): `trim_served_chain`
  in `src/tls/chain.rs` (self-signed trailing trust-anchor drop + WARN with
  counts; `max_served_chain_certs` cap with truncation WARN) applied via the
  wrapping `ChainTrimmingCertResolver` on the ACME path (acceptor.rs) and in
  `build_server_config` on the manual path; manual loader rejects CA-first
  bundles, WARNs >3-cert bundles, checks leaf expiry (WARN ≤7d / ERROR
  expired). No silent drops on either path. Production-shaped 4-cert fixture
  (`tests/helpers/chain_fixture.rs::generate_diagnostic_chain`) verified:
  4 → [leaf, intermediate, cross-signed root YE] with default knob, [leaf,
  intermediate] at cap 2, real webpki handshakes on both anchors.
- **proxy/hsts-middleware** (C1, merged 05b6c90): outermost router layer
  (`router_with_hsts` wired last in `build_router`), upstream
  `Strict-Transport-Security` removed then our value injected, off-by-default
  per site; integration tests cover 200/404/429/502/upgrade-refusals carrying
  HSTS, upstream header replaced not duplicated, redirect listener + plaintext
  health/admin never emit the header, hot-reload enable/disable.
- **ops/admin-status-cert-expiry** (W3, merged 3c17eb3): `days_to_expiry`,
  `last_acme_event`, `last_acme_error`, `renewal_active` on `/admin/status`
  (`src/tls/cert_health.rs`); renewal-stream end emits ERROR and flips the
  persisted `renewal_active=false` (unit-tested with log capture).
- **config/acme-domain-site-coverage** (W4, merged b5ba49e): rule 25 in the
  shared `validate()` arm of the ACME mode check → applies to startup AND
  reload (SIGHUP/admin); reload rejection keeps the old config (tested in
  `src/config/mod.rs` and `src/shutdown.rs`).
- **tls/adr-ocsp-wontfix** (W2, merged 9ec22f3): ADR-031 cross-linked both
  directions with review #013; registered in the ADR tables.

Docs coherence pass: `docs/architecture/config.md` documents the
chain-trimming knob (rule 26), HSTS fields + staged rollout (rule 27), the
ACME coverage rule (25), and `enable_websockets` without contradictions;
stale frontmatter `last_updated` bumped to 2026-12-29. Review #013 found
dispositions: W1 fixed, C1 fixed, W3 mitigated, W4 fixed, W2 wontfix
(ADR-031) — frontmatter flipped to `resolved` since all findings are
dispositioned, matching reviews #005/#006.

Verification: `cargo test` 382 lib + 82 integration = 464 passed, 0 failed
(one transient failure on the very first post-build run did not reproduce in
3 further full runs — timing-sensitive, environmental); `cargo clippy
--all-targets -- -D warnings` clean; `cargo build --release` OK;
`cargo audit` clean (307 crates, exit 0, no advisories/ignores hit).

### Rollout note (review #013 S3)

After deploying this unit to production, **re-run the external TLS scan**
([CertH](https://certh.csr.plus/domain/git.alk.dev), review #013 S3) to
confirm movement: the "certificate chain too long" deduction should clear
(resolver now trims trust anchors) and "HSTS not enabled" should clear once
a site sets `hsts_max_age_secs` ≥ `15552000` (staged: `86400` → observe →
raise, per the config.md guidance). "OCSP stapling not enabled" is expected
to remain — accepted WONTFIX per ADR-031. Scan scores are tracked
externally, in the private system repo — never in this repo.
