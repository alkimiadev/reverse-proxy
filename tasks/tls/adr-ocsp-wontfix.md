---
id: tls/adr-ocsp-wontfix
name: "ADR — OCSP stapling: documented WONTFIX (ecosystem deprecation, CRL direction)"
status: pending
depends_on: []
scope: narrow
risk: low
impact: project
level: implementation
---

## Description

Record the operator-decision outcome for [review #013 W2](../../../docs/reviews/013-tls-health-certh-findings.md)
as a short Architecture Decision Record in `docs/architecture/decisions/`
(follow the numbering/style of the existing ADRs there, e.g.
`004-rustls-acme.md`): **OCSP stapling = WONTFIX, deliberately**.

ADR content (grounded in the review's verified ecosystem facts):

- **Context**: CertH flags "OCSP stapling not enabled" on the external scan
  (part of the A-not-A+ point deduction). The proxy terminates TLS with
  rustls 0.23 (both ACME and manual modes).
- **Facts**: rustls 0.23 can technically staple (the `CertifiedKey`/ServerConfig
  can carry an OCSP DER blob) but ships **no fetcher/verifier/refresher** —
  an AIA fetch loop with renewal scheduling would be entirely our code (or a
  third-party crate such as an OCSP-stapling wrapper, adding an unmaintained-
  ecosystem dependency). rustls-acme 0.12 exposes **no OCSP hooks at all**,
  so the ACME path (the one in production) has no clean integration point.
  The rustls project treats OCSP as effectively deprecated in favor of CRL
  sets, and Let's Encrypt is deprecating its OCSPResponder broadly.
- **Decision**: WONTFIX. Accept the scan deduction; do not build/adopt a
  stapling pipeline.
- **Consequences**: scanners may keep flagging; a compliance requirement that
  mandates OCSP would reopen this ADR. Note the alternative direction
  (CRL-based revocation checking) and that it also is a WONTFIX today for the
  same class of reason.

Also update review #013's open-question list / status fields if the repo has
a convention for that (check how prior reviews marked decided non-fixes, e.g.
review #002 W8's handling) and cross-link ADR ↔ review.

Docs-only change; no code, no dependency changes.

## Acceptance Criteria

- [ ] New ADR file in docs/architecture/decisions/ consistent with existing ADR numbering and style
- [ ] Decision, facts, and reopen-conditions present; production mode (ACME, no OCSP hooks in rustls-acme 0.12) explicitly cited as the deciding constraint
- [ ] Review #013 W2 cross-linked to the ADR (and the ADR links back)
- [ ] docs change only — no code touched

## References

- docs/reviews/013-tls-health-certh-findings.md — W2, S3
- docs/architecture/decisions/ — existing ADR conventions
- rustls/rustls#31 (OCSP status context referenced by the review)

## Notes

> To be filled by implementation agent

## Summary

> To be filled on completion
