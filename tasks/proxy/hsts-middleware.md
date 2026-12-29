---
id: proxy/hsts-middleware
name: HSTS support — per-site dynamic config fields + proxy-router response middleware
status: completed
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

> Implementation notes (this task, 2026-12-29):

- **Injection point**: response middleware `hsts_middleware` (`src/proxy/hsts.rs`)
  layered as the **outermost layer** on the axum proxy router via
  `router_with_hsts` in `src/proxy/mod.rs` (wired last in `build_router`, so it
  runs last on responses and sees 429s from `rate_limit_middleware`, 404s from
  the unknown-host fallback, 5xx from `ProxyError::into_response`, and
  websocket-upgrade refusals). Only `parts.headers` are touched — no body
  buffering, safe with streaming responses (review #009).
- **Edge semantics**: the middleware *always* removes any upstream
  `Strict-Transport-Security` from the response, then injects our value only
  when the resolved policy has `hsts_max_age_secs > 0` — a site with HSTS off
  passes through no HSTS header at all (upstream values are stripped, not
  relayed).
- **Unknown-host 404s**: exact-match site policy covers 429/5xx/200 and
  upgrade refusals. For a `Host` not in the routing table, the policy of the
  most specific configured site with `hsts_include_subdomains = true` whose
  host is a parent domain of the request host applies (RFC 6797
  includeSubDomains semantics); unrelated unknown hosts get no header. 404
  integration tests cover both cases.
- **`hsts_include_subdomains` default**: recorded as an
  **operator-confirmed default `false`** (sticky-risk: affect sibling
  hostnames under the same parent domain; hard to roll back — documented in
  `docs/architecture/config.md` "Note on HSTS").
- **Validation**: `hsts_max_age_secs` is `u64`, so "≥ 0" holds by type;
  negative values are rejected at TOML deserialization (tested).
  `hsts_preload` without a positive `max_age` is a validation error
  (`HstsPreloadRequiresMaxAge`); the `preload` ⇒ `includeSubDomains` pairing
  is documented but intentionally not validated.
- **Merge-awareness**: `SiteConfig` now implements `Default` with the real
  production defaults (scheme `http`, timeouts 5/60, ws/hsts off); all
  existing test fixture literals converted to `..Default::default()` /
  `..SiteConfig::default()` struct-update form so concurrent field additions
  on other branches merge cleanly.
- **Scope guards** verified by tests: redirect listener (`src/tls/redirect.rs`)
  and plaintext health/admin listener (`src/health.rs`) never emit HSTS —
  the header injection is wired only into the proxy router.

## Summary

> Implemented 2026-12-29 on branch `task/proxy-hsts-middleware`.

- Per-site dynamic fields `hsts_max_age_secs` (u64, default 0 = off),
  `hsts_include_subdomains` (bool, default false),
  `hsts_preload` (bool, default false) added to `SiteConfig`
  (`src/config/dynamic_config.rs`), flowing through `FullConfig`
  (`[[listeners.sites]]`) into the hot-reloadable `DynamicConfig`.
- Response middleware `src/proxy/hsts.rs` + `router_with_hsts`
  (`src/proxy/mod.rs`) injected as outermost layer on the proxy router in
  `build_router`; single `Strict-Transport-Security` header
  (`max-age=<N>[; includeSubDomains][; preload]`), upstream header replaced
  (never duplicated), none emitted for max-age 0/absent.
- Validation rule 26 (`src/config/validation.rs`): `HstsPreloadRequiresMaxAge`,
  exercised via `ConfigReloadHandle::reload` as well.
- `docs/architecture/config.md`: `SiteConfig` field table, defaults table,
  HSTS note (injection point, edge semantics, unknown-host matching,
  preload/includeSubDomains pairing, sticky-risk warning, **staged rollout**:
  `86400` → observe → `≥15552000` for the A+ 180-day threshold), validation
  rule 26, TOML example comments.

Verification (`cargo test`, `cargo clippy --all-targets` clean):

- lib tests: **321 passed, 0 failed** (new: 16 unit tests in
  `proxy::hsts` — header forms, off-by-default, policy resolution incl.
  case/port normalization, most-specific-parent, partial-label guards;
  6 in `config` — serde defaults, TOML deserialization, reload applies HSTS
  change, reload rejects preload-without-max-age; 5 validation rule-26 tests;
  health/redirect scope-guard tests).
- integration tests: **61 passed, 0 failed** (new `hsts_tests` module: 14 —
  no-HSTS-by-default 200s, exact header forms, upstream HSTS replaced not
  duplicated (single value asserted), proxy-generated 404 (subdomain +) /
  429 (rate limited) / 502 (upstream down) carrying HSTS, upgrade-refusal
  501 carrying HSTS, hot-reload enabling and disabling without restart,
  redirect-listener and plaintext health/admin exemption).
