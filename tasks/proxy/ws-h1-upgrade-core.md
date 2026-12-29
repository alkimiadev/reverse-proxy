---
id: proxy/ws-h1-upgrade-core
name: Option A h1 upgrade passthrough — dedicated upstream connection, 101 handshake, bidirectional splice
status: pending
depends_on: [proxy/ws-toggle-refusal]
scope: moderate
risk: medium
impact: component
level: implementation
---

## Description

Core fix for [review #011](../../../docs/reviews/011-websocket-upgrade-not-supported-self-ban.md)
C1, using **Option A (hyper plumbing)** — the operator-decided design
(mandatory, not optional: Option B was rejected because the TCP-splice is
h1-only and h2 client support is a requirement; see review addendum
2026-12-29).

Design (h1 client connections; upstream is always HTTP/1.1 per
architecture):

1. **Branch on detected upgrade intent** (from `proxy/ws-toggle-refusal`)
   only when `enable_websockets` is on. Ordinary requests keep the pooled
   `Client` path untouched.
2. **Dedicated upstream connection**: bypass the pooled
   `hyper_util::client::legacy` clients. For `upstream_scheme == "http"`:
   fresh `TcpStream` with the site's `upstream_connect_timeout_secs`, then
   `hyper::client::conn::http1::handshake`. For `upstream_scheme == "https"`:
   same over a tokio-rustls client stream (reuse the client TLS config
   pattern from `create_https_client`).
3. **Re-inject hop-by-hop headers**: build the upstream request from the
   original client request (Host rewrite preserved — reuse
   `build_upstream_request` logic), but this time **deliberately keep/re-add
   `Connection: Upgrade` and the `Upgrade` header** that
   `remove_hop_by_hop` stripped (read pre-strip values captured by the
   toggle task). Strip only what must not cross (`keep-alive`, `te`,
   `proxy-auth*`, `transfer-encoding`).
4. **Handshake relay**: await the upstream response. Non-101 → forward it
   as an ordinary proxied response (with usual hop-by-hop cleaning). 101 →
   relay the full 101 response head (including `Sec-WebSocket-Accept` and
   any extension headers) to the client by returning a
   `SWITCHING_PROTOCOLS` response our side; obtain both ends: server-side
   upgraded IO via `hyper::upgrade::on(...)` on the inbound request
   (works through `serve_connection_with_upgrades`, already wired in
   `src/server.rs`), upstream-side via `hyper::upgrade::on()` on the
   upstream response.
5. **Splice**: `tokio::io::copy_bidirectional` between the two upgraded
   streams for the connection's lifetime. No byte limits apply (the 100 MiB
   body cap must NOT govern spliced streams; body-limit middleware is
   bypassed naturally since the upgrade path never pumps a body).
6. **Timeouts**: connect timeout as above; the handshake (send head →
   receive 101) uses the request timeout as an upper bound; after 101 there
   is **no** request/idle timeout on the spliced bytes (upgraded streams are
   exempt from `upstream_request_timeout_secs` and the connection idle
   watchdog — coordination with `proxy/ws-connection-accounting`).
7. **Failure/teardown**: dead upstream before 101 → 502 (clean close, no
   hung socket); either side drops mid-splice → both ends close, FDs and
   semaphore permit released (the TCP-connection semaphore permit is held
   per-connection in `src/server.rs` and is released when the connection
   task ends — verify the splice task keeps the connection task alive
   correctly, or restructure so it does).
8. **Observability**: REQUEST log line with upstream status 101 for
   successful upgrades.

This is deliberately scoped to **h1 client connections**. The h2
extended-CONNECT path is `proxy/h2-extended-connect-websockets`.

## Acceptance Criteria

- [ ] h1 `GET + Connection: Upgrade + Upgrade: websocket` through the proxy completes a 101 handshake and carries bidirectional traffic end-to-end (see `integration/ws-upgrade-tests`)
- [ ] Upstream 101 response headers (e.g. `Sec-WebSocket-Accept`) are relayed verbatim; hop-by-hop cleanup still applied on non-101 responses
- [ ] Rewritten `Host`/forwarded headers on the upgrade path match the normal proxy path
- [ ] Non-101 upstream responses to upgrade-shaped requests are forwarded normally (e.g. Gitea answering 426 with toggle off, or an app rejecting)
- [ ] Upgrade request to dead upstream → 502; client socket closes cleanly; no FD leak
- [ ] Spliced streams are not subject to body_limit, request timeout, or idle watchdog
- [ ] Mid-splice teardown (either direction) closes both ends and releases the connection semaphore permit (assert via FD/permit accounting in a test)
- [ ] `enable_websockets = false` leaves pooled-client behavior fully intact
- [ ] REQUEST log line shows 101 for successful upgrades
- [ ] `cargo test`, `cargo clippy` pass

## References

- docs/reviews/011-websocket-upgrade-not-supported-self-ban.md — C1 (Option A), addendum 2026-12-29 (operator decision)
- src/proxy/handler.rs, src/proxy/headers.rs, src/server.rs (accept path, `serve_connection_with_upgrades` already in place)
- docs/reviews/009-fix-never-deployed-and-streaming-body-bug.md — body-cap interaction
- hyper docs: `client::conn::http1::handshake`, `upgrade::on`, `tokio::io::copy_bidirectional`

## Notes

> To be filled by implementation agent

## Summary

> To be filled on completion
