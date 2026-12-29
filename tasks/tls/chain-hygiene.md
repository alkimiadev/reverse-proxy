---
id: tls/chain-hygiene
name: Certificate chain hygiene — trim trust anchors from served chain, validate manual bundles, warn on expiry
status: pending
depends_on: [tls/pemfile-migration]
scope: narrow
risk: medium
impact: component
level: implementation
---

## Description

Fix [review #013 W1](../../../docs/reviews/013-tls-health-certh-findings.md)
("certificate chain too long", CertH A 98/100). **Diagnosis is complete**
(addendum 2026-12-29; production details in the private system repo doc
`dev1/tls-chain-diagnostic-2026-12-29.md` — deliberately summarized here to
keep operator info out of this repo): the live deployment serves in ACME
mode, and the served chain is the **untrimmed Let's Encrypt compatibility
chain with trust-anchor copies included** (leaf → intermediate → cross-signed
root → cross-signed second root, 4 certs total). rustls-acme 0.12 does no
chain post-processing. The manual-mode bundle hypothesis is ruled out for
the current prod deployment.

Fix — a shared chain post-processing step applied to the resolved
certificate chain (ACME resolver *and* manual loader) before it reaches
`ResolvesServerCert`:

1. **Trim trust anchors**: drop trailing certs determined to be trust
   anchors (self-signed CA certs, or cross-signed root copies — the
   diagnostic case). Implement as: serve leaf + intermediates only, i.e.
   drop any cert whose subject is a root CA copy (subject matches the
   issuer of the next-removed cert / is not an intermediate needed to build
   a path to a *non*-root issuer). If a fully correct "is this a root"
   determination is impractical, implement the pragmatic version:
   **configurable `max_served_chain_certs` (default 3) plus anchor-drop for
   self-signed trailing certs**, truncating with a WARN that names how many
   certs were dropped and by what rule. Never drop silently.
2. **Manual-mode `load_certs` validation** (hardening, review #006 §5.5
   family): leaf must be first — **reject** (error at startup, not
   auto-reorder) if the first cert is a CA cert; warn if the bundle holds
   more than 3 certs; never silently drop PEM blocks.
3. **Manual-mode expiry check** at startup: WARN (review #006 §5.5 notes
   expiry is unchecked) if the leaf's `not_after` is within 7 days or
   already passed (expired → ERROR).

Verify against the production symptom class using a test fixture that
mimics an ACME-returned 4-cert chain (leaf + intermediate + 2 root copies
built with `rcgen`): after the fix, the served chain in tests contains
exactly leaf + intermediates (or ≤ `max_served_chain_certs`), in order.

## Acceptance Criteria

- [ ] Served chain from the ACME path is trimmed so no trust-anchor copies are sent (test with an rcgen-built 4-cert chain matching the diagnostic shape)
- [ ] `max_served_chain_certs` (or equivalent knob) exists, validates, is documented, and truncation always logs a WARN with counts
- [ ] No silent cert drops on either path (ACME or manual)
- [ ] Manual mode: leaf-first ordering enforced with a startup error when violated; >3-cert bundles WARN
- [ ] Manual mode: startup warning when leaf expires within 7 days; ERROR when already expired
- [ ] Handshake sanity: a trimmed chain still verifies for clients anchoring on the root (covered by existing TLS integration tests plus the new 4-cert fixture)
- [ ] `cargo test`, `cargo clippy` pass

## References

- docs/reviews/013-tls-health-certh-findings.md — W1 + 2026-12-29 addendum (diagnosis)
- docs/reviews/006-attack-surface-review.md — §5.5 unchecked cert validity
- src/tls/config.rs (`load_certs`, `with_single_cert`), src/tls/acme.rs (resolver)
- tasks/tls/pemfile-migration.md — lands in the same file first

## Notes

> To be filled by implementation agent

## Summary

> To be filled on completion
