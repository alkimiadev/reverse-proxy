---
id: tls/chain-hygiene
name: Certificate chain hygiene — trim trust anchors from served chain, validate manual bundles, warn on expiry
status: completed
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

### Trim rule decision (implemented shape)

Two sequential rules applied to the RESOLVED chain in
`src/tls/chain.rs::trim_served_chain` (never fewer than 1 cert is served, and
only the first cert can be the leaf — drops are always trailing):

1. **Self-signed trailing trust-anchor drop**: while the last cert is
   self-signed (`subject` DER bytes == `issuer` DER bytes) AND carries
   `BasicConstraints cA=TRUE`, drop it. "Is a trust anchor" is therefore
   determined structurally, without a trust-store check (which is out of
   scope): exact byte equality of the raw `Name` TLVs is the self-signedness
   test, and the BasicConstraints CA flag (extension OID 2.5.29.19) guards
   against trimming self-signed non-CA leaves. Cross-signed root copies
   (subject != issuer) are NOT caught by this rule — that is the explicit,
   operator-accepted limitation of the pragmatic shape.
2. **`max_served_chain_certs` cap** (default 3, static per-listener config,
   1–16 validated): if the chain still exceeds the cap it is truncated with a
   WARN. This is what removes the *cross-signed* root copies in the diagnosed
   production shape (leaf → LE intermediate → cross-signed root → second
   cross-signed root): after rule 1 the chain is 4 → 3, and if the operator
   wants the cross-signed intermediates gone entirely they lower the knob
   (a value of 2 leaves leaf + intermediate, the strictest common setup).

WARN semantics: each rule logs its own WARN (fields `dropped`, `rule`,
`chain_len_before`, `chain_len_after`, and `max_served_chain_certs` for the
cap) — truncation/dropping can never happen silently on either path. The
ACME path applies trimming inside a wrapper resolver
(`ChainTrimmingCertResolver` around
`rustls_acme::ResolvesServerCertAcme`) at `ResolvesServerCert::resolve`
time, so trimming happens at the resolved-cert layer; a fingerprint cache
(cert-chain bytes → trimmed `CertifiedKey`) guarantees the WARN fires once
per deployed chain, not once per handshake. The manual path applies the same
function inside `build_server_config` before `with_single_cert`.

### Manual-mode hardening (in `src/tls/config.rs::load_certs`)

- Leaf-first: if the first cert parses as a CA (`BasicConstraints cA=TRUE`),
  startup fails with an error naming the bundle path; no auto-reordering.
  (Only bundles with >1 cert are checked; a lone self-signed CA as the only
  cert is tolerated, since it is its own leaf.) If CA-ness cannot be
  determined (no/!parseable BasicConstraints), no error is raised.
- Bundle size: >3 certs WARN (never dropped at load; trimming still applies
  downstream). PEM parsing behavior is unchanged — every non-certificate or
  malformed block still fails the load, so nothing can be dropped silently.
- Expiry: WARN `days_remaining` when the leaf's `not_after` is within 7
  days; ERROR log when already expired. Expiry is checked at startup only,
  consistent with manual mode being restart-dependent.

### Der parsing (no new deps)

x509-parser is only a transitive dep, so a minimal internal DER walker was
written (`src/tls/der.rs`): issuer/subject `Name` TLV extraction for the
self-signedness byte-compare, BasicConstraints CA flag (including the
`critical BOOLEAN` field rcgen emits), and UTCTime/GeneralizedTime
`notAfter` → unix-seconds. RC 5280 field order in TBSCertificate is
issuer → validity → subject (caught by tests; a common misconception is
subject before validity).

### Fixture

`tests/helpers/chain_fixture.rs::generate_diagnostic_chain` builds the
diagnostic shape with rcgen 0.13 (pinned tier, not bumped): leaf →
intermediate → cross-signed "Root YE" (same DN AND same key as the
self-signed Root YE, signed by Root X2's key — true cross-sign) → self-signed
"Root X2". After trimming: `[leaf, intermediate, cross-signed Root YE]`;
with `max_served_chain_certs = 2`: `[leaf, intermediate]` (verifiable by a
client anchoring on Root YE). Handshake sanity is proven with real
rustls/webpki verification (no dangerous verifier) for clients anchoring on
either root.

## Summary

> To be filled on completion

### Implementation & verification evidence (2026-12-29)

Implemented all three pieces plus the fixture. `cargo test` passes end to
end: **318 unit + 58 integration = 376 passed, 0 failed**, including:

- 12 new trim/warn unit tests + 7 new DER-parsing unit tests
  (`src/tls/chain.rs`, `src/tls/der.rs`), including log-capture assertions
  that both trim rules WARN with counts and that expiry ERROR/WARN logs fire.
- 11 new integration tests (`tests/integration_test.rs::chain_hygiene_tests`
  + `tests/helpers/chain_fixture.rs`, `tests/helpers/log_capture.rs`):
  4-cert diagnostic-shape fixture → served chain is exactly leaf +
  intermediates (≤ `max_served_chain_certs`), in order; trimmed chain
  handshakes with clients anchoring on either root (real webpki path
  building, TLS 1.3); CA-first bundle rejected at startup; >3-cert bundle
  WARNs; expired leaf logs ERROR; ≤7-day-remaining leaf WARNs.
- Knob `tls.max_served_chain_certs` (default 3): serde default, validation
  (`MaxServedChainCertsZero`, `MaxServedChainCertsTooLarge` at >16),
  documented in `docs/architecture/config.md` (field + default tables +
  validation rule 26) and summarized in `docs/architecture/tls.md`; test
  fixtures and all `TlsConfig` literals propagated.

`cargo clippy --all-targets -- -D warnings` passes with no warnings. No
dependency changes (Cargo.toml/lock untouched; rcgen stays =0.13).
