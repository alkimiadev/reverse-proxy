---
id: config/acme-domain-site-coverage
name: Validation rule — every site host on an ACME listener must appear in acme_domains
status: pending
depends_on: []
scope: narrow
risk: low
impact: component
level: implementation
---

## Description

Close the config-validation gap from [review #013 W4](../../../docs/reviews/013-tls-health-certh-findings.md):
today an ACME listener can host a site whose `host` is not among its
`acme_domains`. That hostname gets no certificate, and the failure is
invisible at config time — it surfaces only as runtime TLS handshake
failures on that SNI.

Add a validation rule in `src/config/validation.rs` (runs at startup **and**
at reload, like all rules): when a listener's TLS `mode == "acme"`, every
`sites[].host` on that listener must be present in that listener's
`acme_domains` list. Manual mode is exempt (cert serving is SNI-agnostic
there today).

Match semantics: exact hostname match (acme_domains entries are exact
hostnames, not wildcards, in the current config format). If wildcards are
ever supported in `acme_domains`, the rule must be updated then — note the
assumption in a doc comment.

Update: `docs/architecture/config.md` (rule documented alongside the other
validation rules), config test fixtures (`src/config/test_fixtures.rs`),
and any fixture that sets up ACME listeners with sites (fix if a fixture
accidentally violates the new rule).

## Acceptance Criteria

- [ ] Validation rejects a config with a site `host` outside the ACME listener's `acme_domains`, with an error naming the offending host and listener
- [ ] Rule runs on both startup validation and reload validation (reload keeps old config on violation)
- [ ] Existing configs/fixtures that legitimately satisfy the rule are unaffected
- [ ] Unit tests for: violation rejected, matching host accepted, multiple listeners/sites mixed case, reload-path rejection
- [ ] docs/architecture/config.md documents the new rule
- [ ] `cargo test`, `cargo clippy` pass

## References

- docs/reviews/013-tls-health-certh-findings.md — W4
- src/config/validation.rs (ACME checks ~line 155, site checks ~227-272), src/config/test_fixtures.rs
- docs/architecture/config.md

## Notes

> To be filled by implementation agent

## Summary

> To be filled on completion
