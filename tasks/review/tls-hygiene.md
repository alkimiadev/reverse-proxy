---
id: review/tls-hygiene
name: Review TLS hygiene unit and re-verify external scan movement
status: pending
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

- [ ] All five unit tasks completed and consistent (no contradictory knobs: chain trimming, HSTS, and validation rules documented coherently in docs/architecture/config.md)
- [ ] Chain trimming verified against the production-shaped fixture (leaf + intermediates served, anchors dropped, never silently)
- [ ] HSTS behavior verified for: off-by-default, proxy-generated 404/429 carry it, upstream header replaced, redirect/plaintext listeners exempt
- [ ] `/admin/status` returns the new cert/renewal fields; renewal-stop path is loud (ERROR + persisted state)
- [ ] ACME-domain coverage rule active on startup and reload paths
- [ ] OCSP WONTFIX ADR merged and cross-linked; review #013 statuses updated to reflect outcomes (W1 fixed, C1 fixed, W3 mitigated, W4 fixed, W2 wontfix)
- [ ] `cargo test`, `cargo clippy`, release build clean
- [ ] Rollout note appended to Summary: after deployment, re-run the external TLS scan (review #013 S3) to confirm HSTS + chain improvements register; scan scores tracked externally, not in this repo

## References

- docs/reviews/013-tls-health-certh-findings.md — C1, W1–W4, S3
- docs/reviews/012-dependency-staleness-and-rustsec-audit.md — pemfile-migration coordination note

## Notes

> To be filled by implementation agent

## Summary

> To be filled on completion
