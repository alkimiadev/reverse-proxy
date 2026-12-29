---
id: fix/ws-upstream-origin-form-host
name: Origin-form ws upstream request so Gitea's origin check sees the routed Host
status: completed
depends_on: [fix/ws-h2-handshake-header-synthesis]
scope: narrow
risk: low
impact: component
---

## Description

Found in production on 2026-12-29 right after the handshake-header fix:
browser ws attempts now relayed upstream but Gitea answered 403;
`gitea` log: `websocket: accept failed: failed to accept WebSocket
connection: request Origin "git.alk.dev" is not authorized for Host
"127.0.0.1:3000"`.

`build_upgrade_upstream_request` built the upstream target as
**absolute-form** URI (`http://127.0.0.1:3000/-/ws`) — even though the
explicit `Host: git.alk.dev` header was correct on the wire (the earlier
host-header extraction works), Go's `http.ReadRequest` sets
`req.Host = req.URL.Host` for absolute-form request lines, overriding the
header. Gitea's `coder/websocket` `Accept` compares the request `Origin`
host against exactly that `req.Host` — mismatch → 403. (h1 ws browsers were
affected equally; only Origin-less CLI probes like curl got 101.)

### Changes

- `handler.rs`: `build_upgrade_upstream_request` now builds an **origin-form**
  target (`GET /-/ws` path+query, no authority) via new
  `build_origin_form_upstream_uri`; the explicit routed-`Host` header then
  governs Go's `req.Host`. Shared fix for both the h1 RFC 6455 and h2 RFC
  8441 claim paths. Normal (non-upgrade) forwarding untouched.
- Tests: two new head-capture integration tests assert the upstream request
  line is origin-form AND carries the routed site host (h2 extended-CONNECT
  with an Origin header; h1 with Origin). Capture harnesses hold the socket
  open 500ms before closing (close-race found while debugging — a bare
  write+drop can RST before the proxy reads the 101, producing spurious
  `connection closed before message completed`).
- `upgrade_h1.rs`: new unit test asserting origin-form target + Host header
  through `negotiate_h1_upgrade`.

## Summary

`cargo test` 388 lib + 86 integration pass; clippy -D warnings clean; musl
release build verified; deployed to dev1 2026-12-29. Production validation:
h1 upgrade with `Origin: https://git.alk.dev` returns 101 (was 403).
