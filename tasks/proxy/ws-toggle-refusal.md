---
id: proxy/ws-toggle-refusal
name: Websocket config toggle, upgrade detection, and clean-refusal skeleton
status: pending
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

## Summary

> To be filled on completion
