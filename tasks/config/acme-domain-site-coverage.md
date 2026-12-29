---
id: config/acme-domain-site-coverage
name: Validation rule — every site host on an ACME listener must appear in acme_domains
status: completed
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

> Match semantics: exact hostname match between `sites[].host` and the
> listener's `acme_domains`, compared case-insensitively (`eq_ignore_ascii_case`)
> because DNS names are case-insensitive. Wildcards (`*.example.com`) are NOT
> supported in `acme_domains` today — noted in an inline comment next to the
> check in `src/config/validation.rs`; if wildcard support is ever added, the
> rule must be revisited. When `acme_domains` is empty, only
> `AcmeDomainsEmpty` is reported (the coverage check is skipped to avoid
> redundant per-site errors; every site would trivially be uncovered).
> Error variant: `ValidationError::AcmeSiteHostUncovered { bind_addr, host }`,
> message names both the offending host and the listener's bind address.
> Manual mode is exempt; no escape-hatch knob added (prod ACME config is
> compliant per prior check).
> Fixture adjustments: none were strictly required — the shared fixtures
> (`test_static_config()` has an ACME listener with no sites;
> `test_dynamic_config()`'s host `test.local` matches the ACME listener's
> `acme_domains`) and all inline TOML fixtures (src/config/mod.rs,
> src/cli.rs, src/config/static_config.rs, src/health.rs, tests/) already
> satisfy the rule; every code fixture's ACME sites are covered by its
> domains. Added a guard test `test_fixtures_pass_validation()` that runs
> `validate()` on the shared fixtures so future fixture drift fails fast.

## Summary

> Implemented validation rule 25: on an ACME-mode listener, every
> `sites[].host` must appear in the listener's `acme_domains` (exact
> hostname match, case-insensitive; manual mode exempt). The check lives in
> the `"acme"` arm of the TLS-mode validation loop in
> `src/config/validation.rs`, so it runs on both startup and reload
> (SIGHUP/admin) via the shared `validate()`; a violating reload keeps the
> old config active. New error variant `AcmeSiteHostUncovered` names the
> offending host and listener. Docs updated (rule 25 in
> docs/architecture/config.md); tests: 7 unit tests in validation.rs
> (violation rejected w/ host+listener named, covered host accepted,
> case-insensitive accept, manual exemption, mixed 3-listener case, multiple
> uncovered sites, empty-domains skip), reload-path tests in
> src/config/mod.rs (reject + error message) and src/shutdown.rs (SIGHUP
> reload keeps old config), and a fixtures-pass-validate guard in
> test_fixtures.rs. cargo test: 265 unit (was 254) + 45 integration green;
> cargo clippy clean except a pre-existing warning in src/main.rs.
