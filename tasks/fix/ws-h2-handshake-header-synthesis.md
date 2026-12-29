---
id: fix/ws-h2-handshake-header-synthesis
name: Synthesize RFC 6455 handshake fields on the h2 extended-CONNECT translation path
status: completed
depends_on: [proxy/h2-extended-connect-websockets]
scope: narrow
risk: low
impact: component
---

## Description

Found in production during the 2026-12-29 rollout (browser RFC 8441 ws
attempts to `/-/ws` relaying Gitea 400s; `gitea` log:
`websocket: accept failed: ... missing Sec-WebSocket-Key`).

RFC 8441 extended-CONNECT requests carry no `Sec-WebSocket-Key` /
`Sec-WebSocket-Version` — those fields exist only for the RFC 6455 h1
handshake. `claim_h2_upgrade` translates the extended CONNECT into an h1
upgrade for the (always-h1) upstream, but `reinject_upgrade_headers` only
re-added `Upgrade`/`Connection`, so the synthesized h1 handshake reached
Gitea with no key and Go's websocket stack rejected it with 400.

The e2e test missed this because its h2 client (a raw `h2::client` stream)
sent a `Sec-WebSocket-Key` anyway — real browsers (Chrome) do not.
Production exposed the fidelity gap.

### Changes

- `upgrade_h1.rs`: new `synthesize_ws_handshake_fields_if_missing` —
  generates a fresh 16-byte base64 key and inserts `Sec-WebSocket-Version: 13`
  only when missing; existing client headers are never overwritten (still
  exercised by the h1 path tests).
- `handler.rs` `claim_h2_upgrade`: applies the synthesis after
  `reinject_upgrade_headers`.
- e2e test `h2_extended_connect_websocket_completes_rfc8441_handshake_and_echoes`
  made RFC-strict: extended CONNECT now sends no key/version; the tungstenite
  echo upstream accepts only a valid synthesized key, so the h2 translation
  is end-to-end validated.
- `Cargo.toml`: `base64 = "=0.23.1"` (already present in the lock as a
  transitive; no version drift).

## Summary

`cargo test` 387 lib + 84 integration pass (3 new unit tests);
`cargo clippy -D warnings` clean; musl release build verified. Deployed to
dev1 2026-12-29 in place of the `1f484ef` binary deployed earlier the same
day (rollout checklist for the flip resumed after the fix).
