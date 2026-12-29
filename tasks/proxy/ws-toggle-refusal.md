---
id: proxy/ws-toggle-refusal
name: Websocket config toggle, upgrade detection, and clean-refusal skeleton
status: completed
depends_on: []
scope: narrow
risk: low
impact: component
level: implementation
---

## Description

Foundation for [review #011](../../../docs/reviews/011-websocket-upgrade-not-supported-self-ban.md)
C1/S2, sized to land independently of the upgrade core (the core task
`proxy/ws-h1-upgrade-core` builds on this detection point).

Three pieces:

1. **Config toggle** — add `enable_websockets` (default `true` once the
   upgrade core lands; while the core does not exist yet, the flag gates
   nothing and defaults to `false` so a no-op landing is behavior-identical).
   Decide placement: global static-config field is acceptable (websocket
   passthrough changes connection lifecycle semantics), but a per-site field
   is preferred if trivial — follow how review #007 config fields were
   placed. Update config docs and test fixtures.
2. **Upgrade detection before stripping** — in `proxy_handler`
   (`src/proxy/handler.rs`), detect upgrade intent from the *original*
   request headers (presence of `Connection` header naming `upgrade`, plus
   `Upgrade` header; also flag `method == CONNECT`) **before**
   `remove_hop_by_hop` runs (handler.rs line ~60), since that call strips
   `connection`/`upgrade` (see review #011 addendum). Attach the detection
   result (e.g. request extension) so the upgrade core can branch on it
   without re-parsing. When the toggle is off, behavior must be exactly
   today's (strip + forward → upstream 405/426).
3. **Clean-refusal skeleton** — a central `refuse_upgrade()` returning a
   well-formed response that both cores and the h2 task reuse: h1
   `Connection: Upgrade` requests → `501 Not Implemented` (or `426` with an
   honest header set — pick one, document in code), `CONNECT` → `405`, h2
   extended-CONNECT → `501` fast (never a hang). Each refusal is
   REQUEST-logged like today. Wire it into `ProxyError` or a sibling type so
   logging stays structured.

**Log noise (S2)**: refused upgrade requests currently log at INFO with tiny
durations; retry storms are the fail2ban fuel. Introduce a WARN with basic
coalescing (e.g. one WARN per host+path per minute) for refused upgrades —
this becomes the visibility signal when WS is *supported* but a client keeps
falling back (regression detector).

## Acceptance Criteria

- [ ] `enable_websockets` config field exists, validates, is documented in docs/architecture/config.md, and appears in test fixtures
- [ ] Upgrade intent is detected from pre-strip headers and available to the handler as a typed marker (request extension or early branch)
- [ ] With toggle off: byte-identical behavior to today (strip + forward; no new responses)
- [ ] `refuse_upgrade()` exists and is used for all upgrade-shaped requests when the core says "not supported"; no hang path
- [ ] Refusals are REQUEST-logged with the existing structured format
- [ ] WARN-with-coalescing on refused upgrades; INFO fallback for supported upgrades' normal traffic
- [ ] `cargo test`, `cargo clippy` pass; unit tests cover detection edge cases (multiple Connection tokens, case-insensitivity, CONNECT vs GET+Upgrade)

## References

- docs/reviews/011-websocket-upgrade-not-supported-self-ban.md — C1, C2 (refusal branch), S2
- src/proxy/handler.rs (detection point ~line 58-60), src/proxy/headers.rs (`remove_hop_by_hop`), src/proxy/error.rs
- docs/architecture/config.md — config surface

## Notes

> To be filled by implementation agent

- **Refusal code: `501 Not Implemented` chosen over `426 Upgrade Required`.**
  Rationale: `426` instructs the client *to retry with an upgrade* — sending it
  while we still refuse would produce a retry loop (extra fail2ban fuel, the
  exact pathology from review #011). `501` honestly states the feature is not
  implemented; clients that fall back to polling will do so after the first
  attempt. `Acceptance: 501` carries no lie ("honest headers" only matter for
  a 426 answer). Plain h1 `CONNECT` answers `405 Method Not Allowed` and h2
  extended-CONNECT (`:protocol` present, detected via hyper's
  `hyper::ext::Protocol` request extension which the h2 server inserts;
  `enable_connect_protocol` is already on) answers `501` fast — never a hang.
  No `Allow` header is emitted on the `405` (the proxy forwards arbitrary
  methods, so an authoritative Allow list does not exist).
- **Config-field placement: per-site (`SiteConfig`, dynamic), not a global
  StaticConfig field.** Rationale: websocket passthrough is a per-backend
  property (Gitea needs it, static sites don't), the field is trivially
  serde-defaultable like the per-site timeout fields of review #007/ADR-015,
  and per-site makes it hot-reloadable via admin/SIGHUP reload. Wiring was also
  strictly simpler: the handler already has `site` from `config.lookup()` at
  the detection point, whereas a static field would have required threading
  `StaticConfig` into `ProxyState`/router state. `#[serde(default)]` (=
  `false`) keeps old configs parsing unchanged; a `bool` needs no extra
  validation rule.
- **Toggle semantics while the upgrade core is absent**: `false` (default) →
  byte-identical to today (strip + forward; no new responses, verified by
  tests asserting the legacy forward path incl. hop-by-hop stripping).
  `true` → all upgrade-shaped requests are answered by `refuse_upgrade()`
  (501/405) instead of forwarding to the upstream; this replaces the noisy
  upstream 405/426 with a clean local refusal and is what the h1/h2 cores will
  replace once they land.
- **Log noise (S2)**: refusals are REQUEST-logged like every proxied request;
  additionally a coalesced `UPGRADE_REFUSED` WARN (host+path key, 60 s
  window, std-Mutex map capped at 4096 entries with window-based retain
  sweep) fires once per key per window. Detection intent is attached to the
  request as an `UpgradeIntent` extension (pre-strip, before
  `remove_hop_by_hop`) so the upgrade core can branch without re-parsing.

## Summary

> To be filled on completion

- `SiteConfig.enable_websockets: bool` added (`#[serde(default)]` =
  `false`), documented in `docs/architecture/config.md` (SiteConfig table,
  defaults table, TOML example + behavior note) and present in
  `test_fixtures.rs`.
- New `src/proxy/upgrade.rs`: `detect_upgrade_intent` (case-insensitive,
  multi-token `Connection` matching incl. multiple header lines and
  comma-separated tokens, requires both the `upgrade` Connection token and an
  `Upgrade` header; `CONNECT` method detection), `refuse_upgrade()` (501 /
  405 / 501-extended-connect, no hang path), `UpgradeIntent` request
  extension, and `RefusalWarnCoalescer` (per host+path, 60 s). Detection runs
  in `proxy_handler` before `inject_proxy_headers`/`remove_hop_by_hop`. New
  `ProxyError::{UpgradeNotSupported, ConnectMethodNotAllowed}` wire refusals
  into the structured-error path. `ProxyState` gained the coalescer (wired in
  `main.rs` and tests).
- Toggle-off path verified behavior-identical; toggle-on serves clean
  refusals with REQUEST logging + coalesced WARN.
- Verified: `cargo test` → 280 unit + 47 integration all green (baseline 254
  + 45; +26 unit from `upgrade.rs`/handler tests, +2 integration), `cargo
  clippy` → no new warnings (one pre-existing unrelated `useless_conversion`
  in `src/main.rs:237` also present on main). `Cargo.toml`/`Cargo.lock` not
  touched (no new deps).
