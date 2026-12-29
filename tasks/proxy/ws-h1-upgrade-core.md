---
id: proxy/ws-h1-upgrade-core
name: Option A h1 upgrade passthrough — dedicated upstream connection, 101 handshake, bidirectional splice
status: completed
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

- **Where the upgrade branch lives**: `proxy_handler` (`src/proxy/handler.rs`)
  keeps the detection point from the toggle task and branches to a new
  `claim_h1_upgrade()` only when `enable_websockets` is on AND
  `UpgradeIntent::h1_upgrade_claimable()` (=`wants_upgrade` && !`extended_connect`
  && the pre-strip `Upgrade` header value was captured). New module
  `src/proxy/upgrade_h1.rs` holds the dedicated-connection plumbing:
  `negotiate_h1_upgrade()` (DNS → `TcpStream` under `connect_timeout` → optional
  tokio-rustls client TLS under `connect_timeout` →
  `hyper::client::conn::http1::handshake` → `send_request` under
  `request_timeout`), `reinject_upgrade_headers()`, `apply_101_head_relay()`
  and `splice_upgraded_streams()`. Ordinary requests keep the pooled-client
  path byte-identical.
- **Permit lifetime**: hyper 1.13's `UpgradeableConnection` (server side,
  `serve_connection_with_upgrades`) returns `Ready` as soon as the 101 is
  dispatched and the upgraded IO is handed off — without restructuring, the
  connection task (which holds the semaphore permit + `InFlightGuard` in
  `src/server.rs`) would drop the permit right after the handshake while the
  splice lives. Restructured with a per-connection `SpliceTracker`
  (`src/server.rs`, watch-channel-based): the handler registers synchronously
  before returning the 101 (moving a `SpliceGuard` into the splice task); the
  connection task, after the `select!` (serve vs idle watchdog), awaits
  `SpliceTracker::wait_until_idle()` so permit + in-flight guard are held for
  the entire splice lifetime. The tracker guard also bumps the connection's
  `IdleState.in_flight`, which keeps the idle watchdog from firing while a
  splice is alive (closing the pre-handoff race). The h2 branch creates no
  tracker.
- **Hyper 1.13 specifics (important for the h2 task)**:
  - The *client*-side `Connection` future returned bare by
    `client::conn::http1::handshake` calls `pending.manual()` on
    `Dispatched::Upgrade` — the upgraded IO is **not** handed off; you must use
    `conn.with_upgrades()` (requires `T: Send + 'static`) and poll it:
    `UpgradeableConnection` fulfills the pending and yields the `Upgraded` IO
    to `hyper::upgrade::on(&mut response)`.
  - Server side: `hyper::upgrade::on(&mut request)` consumed *from inside the
    axum handler* before returning the 101 works through the tower layers —
    hyper inserts the `OnUpgrade` extension into the request extensions at
    parse time (`Wants::UPGRADE`), the dispatcher fulfills it after the 101 is
    written; on any non-101 answer it cancels cleanly (no keep-alive impact).
  - Any 101 response head is treated as `is_last`; hyper does not rewrite or
    strip the relayed `Connection`/`Upgrade`/`Sec-WebSocket-Accept` headers,
    so upstream 101 heads cross verbatim (we still remove `server` per the W8
    policy).
  - There is no `hyper::rt::ReadWrite` trait — the two connect schemes use
    separate typed branches into a generic `establish_upstream_connection()`.
- **Body limit verified naturally bypassed**: body-limit/`Limited` only acts
  when a body is pumped; the upgrade path never pumps the (empty) request body
  and the post-101 splice has no body wrapper at all.
- **HTTPS upstream**: reuses a single `rustls::ClientConfig`
  (`create_client_tls_config()`, also feeding `create_https_client`), stored on
  `ProxyState` so native root certs are loaded once; per-connection
  `TlsConnector` with `ServerName` from upstream host (bracketed-IPv6 aware).

## Summary

> To be filled on completion

- Implemented Option A h1 upgrade passthrough: `UpgradeIntent` captures the
  pre-strip `Upgrade` token (`upgrade_token`, `h1_upgrade_claimable()`); new
  `src/proxy/upgrade_h1.rs` (dedicated upstream connection, header re-injection,
  101 head relay, `tokio::io::copy_bidirectional` splice, failure taxonomy);
  `claim_h1_upgrade()` in `src/proxy/handler.rs` wired into the
  `enable_websockets` branch (dead-upstream → 502, timeouts → 504, non-101 →
  forwarded with hop-by-hop cleaning and `server` stripped, 101 → relayed
  verbatim + splice + REQUEST log with status 101). `src/server.rs` gained the
  `SpliceTracker` permit-lifetime wiring (tracker inserted into requests via
  `ConnectInfoService`, connection task waits for splice completion before
  dropping the permit + in-flight guard; idle watchdog blocked while splices
  live). `ProxyState` gained the shared `client_tls_config`. H2
  extended-CONNECT and plain CONNECT keep the toggle-task refusals (501/405).
  No new dependencies (Cargo.toml/Cargo.lock untouched).
- **Test evidence**: `cargo test` → 369 lib (baseline 348, +21) + 73
  integration (baseline 72, +1), plus doc-tests. New tests: unit —
  `upgrade_h1::*` (dead-port connect failure, connect-timeout classification,
  live-upstream 101 `Switched` with `Sec-WebSocket-Accept` relayed verbatim and
  `server` still present, live-upstream non-101 `Forward`, reinject header
  tests, `apply_101_head_relay`, `upstream_host_part` incl. bracketed IPv6,
  failure classification), `server::tests::splice_tracker_*` (4 tests: counts,
  immediate idle wait, blocked wait unblocked by guard drop, watchdog can't
  fire while guard held); integration-level oneshot —
  `upgrade_request_claimed_when_websockets_enabled_reaches_dead_upstream_502`,
  `toggle_on_upgrade_to_live_upstream_relays_101_head` (relay + `server`
  removal), `toggle_on_upgrade_non_101_forwarded_with_hop_by_hop_cleaned`,
  `consecutive_h1_upgrade_claims_to_dead_upstream_all_answered_without_hang`;
  full end-to-end over real TLS in `server::tests` —
  `h1_upgrade_e2e_replies_101_and_splices_bidirectionally` (101 + verbatim
  headers + no `server` header, bidirectional byte echo through the splice,
  upstream asserts rewritten `host`/re-injected `upgrade`/`connection` +
  injected `x-real-ip`, client drop → upstream closes →
  **connection semaphore permit observed released**) and
  `h1_upgrade_e2e_dead_upstream_answers_502_and_closes_client` (502 head +
  permit released); integration — `upgrade_claim_path_response_carries_hsts`
  (502 carries HSTS) + `upgrade_refusal_response_carries_hsts` (h2
  extended-CONNECT still 501, HSTS intact) and
  `test_proxy_claims_upgrade_when_websockets_enabled_and_forwards_non_101_with_upgrade_headers`
  (re-injected headers reach a real axum upstream: `connection=true|upgrade=true`).
- `cargo clippy --all-targets` clean; `cargo build --release` succeeds.
