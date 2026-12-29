# ADR-031: OCSP Stapling — Wontfix

## Status

Accepted (Wontfix)

## Context

An external TLS health scan (CertH) of `git.alk.dev` flags "OCSP stapling not
enabled" as part of the A-not-A+ point deduction (operational review
[#013 W2](../../reviews/013-tls-health-certh-findings.md)). The proxy
terminates TLS with rustls 0.23 in two modes: rustls-acme (ACME, the
production mode) and manual PEM cert paths.

The verified state of the ecosystem, as established in review #013 W2:

- rustls 0.23 *can* staple server-side — the `ServerConfig`/`CertifiedKey`
  can carry an OCSP DER blob — but rustls ships **no fetcher, verifier, or
  refresher**. Producing a stapled response means building our own AIA fetch
  loop with renewal scheduling, or adopting a thin third-party wrapper (e.g.
  `ocsp-stapler`) from an ecosystem the rustls project itself does not
  maintain.
- rustls-acme 0.12 exposes **no OCSP hooks at all**. ACME mode is the mode
  in production, so it has no clean integration point for stapling — this is
  the deciding constraint.
- The rustls project treats OCSP as effectively deprecated in favor of CRL
  sets (see rustls/rustls#31).
- Let's Encrypt is deprecating its OCSPResponder broadly, so even a
  hand-built stapling pipeline would have a shrinking supply of OCSP
  responses to staple.

## Decision

**WONTFIX.** Do not build or adopt an OCSP stapling pipeline. Accept the scan
point deduction.

The alternative direction — CRL-based revocation checking — is also WONTFIX
today, for the same class of reason: revocation checking is not implemented
anywhere in our stack today and, in a leaf-terminating edge proxy, it is a
client-side concern.

## Rationale

- **Production mode has no integration point**: rustls-acme 0.12 offers no
  OCSP hooks, and ACME is the mode production runs. Any stapling pipeline
  would have to intercept or wrap the ACME-resolved certificate chain, with
  no supported seam to do it.
- **Entirely our code otherwise**: rustls provides the container for the DER
  blob but none of the fetcher/verifier/refresher machinery. Building it is
  nontrivial operational code (AIA fetch, scheduling, error handling) whose
  failure modes we would own.
- **Ecosystem is moving away from OCSP**: rustls treats it as deprecated in
  favor of CRL sets, and Let's Encrypt is deprecating its OCSPResponder.
  Investing in a deprecated revocation mechanism is effort spent against the
  current direction.
- **Scanners flag it reflexively**: many scanners flag missing OCSP stapling
  regardless of the deprecation trajectory; the deduction is accepted as
  noise.

## Consequences

**Positive:**
- No unmaintained-ecosystem dependency, no bespoke AIA fetch/refresher code
  to own
- Effort stays on the findings review #013 recommends acting on (HSTS,
  chain hygiene, ACME renewal monitoring)

**Negative:**
- CertH (and similar scanners) may keep flagging "OCSP stapling not
  enabled"; the A+ deduction remains
- Clients that consult revocation information get none from us; they fall
  back to their own revocation strategy

**Reopen condition:** A compliance requirement or audit that mandates OCSP
stapling reopens this ADR. At that point the manual mode is the easier path
(mutable `CertifiedKey` OCSP blob); ACME mode would still lack first-class
hooks.

## References

- [Review #013 W2](../../reviews/013-tls-health-certh-findings.md) — the
  finding and operator decision this ADR records
- ADR-004: ACME-primary certificate management (production mode)
- rustls/rustls#31 — OCSP status context (effectively deprecated, CRLs
  preferred)
- ADR-012: cipher suite restriction (the TLS hardening baseline of these
  scans)
