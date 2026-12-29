---
id: proxy/hsts-middleware
name: HSTS support — per-site dynamic config fields + proxy-router response middleware
status: pending
depends_on: [ops/dep-security-bumps, tls/pemfile-migration]
scope: moderate
risk: medium
impact: component
level: implementation
---

## Description

Implement HSTS ([review #013 C1](../../../docs/reviews/013-tls-health-certh-findings.md))
— the only finding blocking A+ on the external scan. HSTS is currently
absent everywhere (`grep -ri hsts src/` → 0 matches).

Design (per review #013, which the implementation must follow):

1. **Config surface — per-site fields in `SiteConfig`, which lives in
   *dynamic* config** (`src/config/dynamic_config.rs`), so settings are
   hot-reloadable via SIGHUP/admin reload:
   - `hsts_max_age_secs` — 0/absent = off
   - `hsts_include_subdomains` — optional bool. **Operator decision
     pending** on scope: subdomains affect sibling hostnames under the same
     parent domain and HSTS is sticky client-side. Default `false`; note in
     the config docs that flipping it on is hard to roll back.
   - `hsts_preload` — optional bool, default `false`; document that
     `preload` also requires `includeSubDomains` per the preload list
     requirements.
   - Validation: `hsts_max_age_secs` must be ≥0; `hsts_preload` without
     positive max-age is a validation error.
   - **Rollout requirement**: document the staged rollout (short max-age
     e.g. 86400 → observe → raise to ≥15552000 for the A+ threshold, 180
     days) in docs — operators apply it via config, the code just serves
     what is configured.
2. **Injection point — response middleware on the axum proxy router**
   (`src/proxy/mod.rs`), NOT only the handler's response-mutation block in
   `handler.rs:130-137`: proxy-generated responses (404 unknown host, 429
   rate-limit, 5xx via `ProxyError::into_response`) must carry HSTS too.
   Only the headers are touched (`parts.headers`), so this does not
   conflict with streaming bodies (review #009).
3. **Edge-proxy semantics**: strip any upstream `Strict-Transport-Security`
   header before injecting our own (XFF-style "replace, not append",
   `src/proxy/headers.rs`).
4. **Scope guards**: HSTS over plaintext is void — do NOT set it on the
   HTTP→HTTPS redirect listener (`src/tls/redirect.rs`) or on
   plaintext-local health/admin endpoints. Add a test proving the
   redirect listener emits no HSTS header.
5. **Format**: emit a single `Strict-Transport-Security` header:
   `max-age=<N>` plus `; includeSubDomains` / `; preload` when configured.
   No header at all when max-age is 0/absent for that site.

## Acceptance Criteria

- [ ] Per-site `hsts_*` fields on dynamic `SiteConfig`, hot-reloadable; absent/0 means "no HSTS for that site"
- [ ] Proxy-router response middleware injects HSTS on any-site-matched responses — upstream 200s, and proxy-generated 404/429/5xx
- [ ] Upstream `Strict-Transport-Security` is replaced (never duplicated/appended)
- [ ] HTTP redirect listener and plaintext health/admin endpoints never emit HSTS (test)
- [ ] Unit + integration tests: off-by-default, correct header form with each flag, hot-reload applies without restart
- [ ] Validation rules implemented with test fixtures; config docs (docs/architecture/config.md) updated including the staged-rollout guidance
- [ ] `cargo test`, `cargo clippy` pass

## References

- docs/reviews/013-tls-health-certh-findings.md — C1 (full design), S3 (post-change scan re-verify)
- src/proxy/mod.rs (middleware stack), src/proxy/handler.rs:130-137, src/config/dynamic_config.rs, src/tls/redirect.rs
- RFC 6797 (HSTS)

## Notes

> To be filled by implementation agent

## Summary

> To be filled on completion
