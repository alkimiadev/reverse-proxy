---
id: proxy/h2-extended-connect-websockets
name: RFC 8441 h2 extended-CONNECT websocket support (implement; refusal only as documented fallback)
status: pending
depends_on: [proxy/ws-h1-upgrade-core, proxy/ws-connection-accounting]
scope: moderate
risk: high
impact: component
level: implementation
---

## Description

C2 of [review #011](../../../docs/reviews/011-websocket-upgrade-not-supported-self-ban.md),
elevated from "decision" to **implementation** by the operator's 2026-12-29
call: browsers negotiate h2 via ALPN on this TLS-terminating proxy and use
RFC 8441 extended CONNECT (`:protocol: websocket`) for `wss://` — they do
**not** fall back to h1 for websocket attempts on an h2 connection. Without
this, every upgraded session on an h2 client connection still fails,
making the h1 core partial.

Both h2 builders already call `enable_connect_protocol()`
(`src/server.rs:464,491`). What is missing is completing the extended-CONNECT
upgrade end-to-end and splicing to the upstream:

1. **Research/verify hyper's h2 upgrade surface** (first step, time-boxed):
   determine whether hyper's h2 server path (with
   `serve_connection`/`serve_connection_with_upgrades` on the http2 builder)
   delivers an incoming extended CONNECT as a request bearing the
   `:protocol` pseudo-header / `Protocol` extension and an `OnUpgrade`
   handle reachable from the axum/handler layer on the currently pinned
   hyper version (post `ops/dep-maintenance-bumps`, hyper ≈1.13). Document
   the verified mechanics in this task's Notes before building on them.
2. **Implement the h2 splice**: on an h2 extended-CONNECT-for-websocket
   request with `enable_websockets` on, respond 101-equivalent (h2
   `:status: 200`? — per RFC 8441 the CONNECT response uses 2xx on success,
   verify exact semantics against hyper's server representation), obtain
   server-side upgraded stream, then follow the exact same dedicated-upstream
   + `copy_bidirectional` splice as the h1 core (share the splice code; only
   the client-side upgrade acquisition differs).
3. **Fallback (only if step 1 proves the crate stack genuinely cannot be
   made to support RFC 8441)**: ship the fast, clean refusal from
   `proxy/ws-toggle-refusal` on the h2 path, document the limitation
   prominently (config docs + review status), and surface a loud WARN — do
   **not** silently degrade. If the fallback is taken, add a follow-on
   blocker note about the missing feature. Given h2 support is a firm
   requirement, prefer upgrading/moving crates over falling back.
4. **Keep-alive interplay (folds in review #011 W2 h2 half, and review #007
   C1)**: extended-CONNECT streams are long-lived and hyper-managed; confirm
   `keep_alive_interval`/`keep_alive_timeout` (set from
   `connection_idle_timeout`) do not reap established extended-CONNECT
   streams — PING-based keep-alive at frame level is connection-wide, but
   the idle watchdog branch in `src/server.rs` watches *stream* activity;
   verify and adjust the watchdog so spliced h2 streams are protected, with
   a test.
5. **Tests**: extend `integration/ws-upgrade-tests` h2 test from "fast
   refusal" to full RFC 8441 echo through the proxy over an h2 connection
   (WS client over h2 via tokio-tungstenite or a raw h2 client), plus
   keep-alive/no-reap assertions.

## Acceptance Criteria

- [ ] Verified write-up in task Notes of how hyper (pinned version) exposes h2 extended-CONNECT requests/upgrades server-side
- [ ] `wss://` attempt on an h2-ALPN connection completes the RFC 8441 handshake through the proxy and echoes bidirectionally (integration test)
- [ ] Splice code shared with the h1 core (no forked copy-paste implementation); only client-side acquisition differs
- [ ] h2 keep-alive/idle watchdog provably does not reap extended-CONNECT streams (test)
- [ ] If (and only if) a crate-limitation fallback shipped: refusal is fast and clean, WARN logged, limitation documented (this outcome must be escalated to the operator before merging)
- [ ] `cargo test`, `cargo clippy` pass

## References

- docs/reviews/011-websocket-upgrade-not-supported-self-ban.md — C2, W2, S1.4
- docs/reviews/007-connection-lifecycle-and-deployment-drift.md — keep-alive semantics origin
- src/server.rs (h2 builder branches, `enable_connect_protocol`, idle watchdog)
- RFC 8441 — Bootstrapping WebSockets with HTTP/2

## Notes

> To be filled by implementation agent

## Summary

> To be filled on completion
