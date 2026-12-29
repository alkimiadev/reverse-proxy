---
id: integration/ws-upgrade-tests
name: WS echo fixture + integration tests for upgrade passthrough
status: completed
depends_on: [proxy/ws-h1-upgrade-core]
scope: moderate
risk: medium
impact: phase
level: implementation
---

## Description

Test scaffolding for [review #011](../../../docs/reviews/011-websocket-upgrade-not-supported-self-ban.md)
S1, covering the h1 upgrade core (parallelizable with the accounting and h2
tasks once the core lands). Reuse the existing integration-test harness
(`tests/integration_test.rs`, `tests/helpers/`, `rcgen` self-signed certs,
`reqwest`).

1. **WS echo upstream fixture**: a tiny local WebSocket echo server as a
   test helper (`tokio-tungstenite` as a dev-dependency — exact-pin it),
   serving an h1 101 route.
2. **S1 coverage** (all through the real TLS listener):
   - h1 `Connection: Upgrade` → upstream 101 → bidirectional echo through
     the proxy (client sends frames, receives them back verbatim)
   - mid-stream teardown (client or upstream drops) releases FDs /
     semaphore permits — assert via permit/FD accounting, guarding the
     review #007 C1 regression family
   - upgrade request to a dead upstream → 502, client socket closed cleanly
   - `enable_websockets = false` → today's behavior (strip + forward →
     upstream 426/405), no 101 ever served
   - upgrade request to a non-websocket route on a live upstream →
     upstream's status forwarded faithfully
3. **fail2ban filter regression test (S1.5)**: a static test asserting the
   repo's `deploy/fail2ban/filter.d/reverse-proxy-badbots.conf` always
   contains the `/-/ws` negative lookahead on the CONNECT-line failregex
   (mirrors the dev1 `fail2ban-regex` checks from the 2026-10-29 incident;
   keeps the repo copy and dev1 copy from drifting apart silently).
4. **h2 refusal test** (for the C2 interim): an h2-ALPN client attempting
   websocket via extended CONNECT receives a fast, clean refusal — never a
   hang (test only requires "fast + no hang" until
   `proxy/h2-extended-connect-websockets` lands, at which point this test
   should be extended or replaced by a full RFC 8441 echo test in that
   task).

## Acceptance Criteria

- [ ] `tokio-tungstenite` (or equivalent WS client lib) added as exact-pinned dev-dependency
- [ ] Echo-upstream test helper lives in `tests/helpers/`, integrates with existing TLS fixture pattern
- [ ] All S1 items above have named integration tests (`cargo test --test integration` green)
- [ ] FD/permit teardown assertions included for both teardown directions
- [ ] fail2ban filter lookahead regression test present and green
- [ ] h2-extended-CONNECT attempt on h2 connection resolves fast (no hang) with current behavior
- [ ] `cargo test`, `cargo clippy` pass

## References

- docs/reviews/011-websocket-upgrade-not-supported-self-ban.md — S1, S2
- tests/helpers/, tests/integration_test.rs — existing harness
- deploy/fail2ban/filter.d/reverse-proxy-badbots.conf — lookahead being guarded

## Notes

> To be filled by implementation agent

### Fixture design

- `tests/helpers/ws_fixture.rs` — real WebSocket fixtures on top of
  `tokio-tungstenite`:
  - `spawn_ws_echo_upstream()` — TCP listener + `accept_async` echo server
    (echoes every data message until the peer closes); accepts multiple
    successive connections.
  - `spawn_ws_echo_then_drop_upstream(n)` — echoes `n` messages, then drops
    the underlying `TcpStream` *abruptly* (no websocket close frame, raw FIN)
    — the honest mid-stream upstream-teardown shape.
  - `connect_websocket_through_proxy(addr, host, path)` — opens a plain TLS
    stream to the proxy, hand-writes the websocket upgrade request bytes,
    asserts a relayed `101` + `sec-websocket-accept` head, then wraps the
    raw `TlsStream` via `WebSocketStream::from_raw_socket(.., Role::Client)`
    so the test speaks real wire-level WS frames through the real TLS
    listener (tungstenite's `connect_async` cannot route through a proxy).
- `tests/helpers/tls_harness.rs` — shared TLS/listener harness, deduplicated
  out of `idle_timeout_tests` (which now uses it): rcgen `test.local`
  acceptor with ALPN h2+http/1.1 (via `build_manual_server_config_from_certs`
  as in production), `NoVerifyVerifier` client config with optional ALPN pin
  (with connect retry to survive parallel-suite load), and `HttpsProxy` —
  `serve_https_listener` + `build_router` + `ConnectionSemaphore` +
  `InFlightCounter` with `await_idle(timeout)` doing the FD/permit
  accounting assertions (poll `InFlightCounter` to 0, then acquire a
  `ConnectionSemaphore` permit).

### Dependency pins (dev-only, Cargo.toml + Cargo.lock)

- `tokio-tungstenite = { version = "=0.30.0", default-features = false, features = ["handshake"] }`
  (latest upstream line; `handshake`-only, no TLS features needed since the
  fixture only does accept/server-side and raw-stream client handshake)
- `h2 = "=0.4.21"` (same version already in the tree via hyper 1.13.1 —
  zero duplicate build)

### How the non-WS-route and h2 tests work

- **non-WS route** (`upgrade_request_to_non_ws_route_relays_upstream_status_faithfully`):
  site has `enable_websockets = true` (claim path) but the upgrade-shaped
  request targets `/plain` on a live axum upstream that answers plain 200.
  The dedicated-connection negotiation takes the `Forward` path and the
  upstream's 200 (headers + body) must be forwarded verbatim — no 101, no
  501.
- **h2 refusal** (`h2_extended_connect_websocket_attempt_resolves_fast_with_default_refusal`):
  plain h2 crate *client* over a real TLS stream pinned to ALPN `h2`
  (asserted via `alpn_protocol()`), then `h2::client::handshake` + a
  CONNECT request with the `h2::ext::Protocol::from_static("websocket")`
  extension (true RFC 8441 extended CONNECT on the wire). Upstream is a dead
  port to prove no upstream dialing happens. The response future must
  resolve within 3s and status must be 501 NOT IMPLEMENTED (today's
  `UpgradeNotSupported` fast refusal). When
  `proxy/h2-extended-connect-websockets` lands, extend exactly the
  client-side block (handshake + ALPN + request build) into an RFC 8441
  echo test.

### Replacement/dedup decisions

- The two `src/server.rs` e2e lib tests from the core task
  (`h1_upgrade_e2e_replies_101_and_splices_bidirectionally`,
  `h1_upgrade_e2e_dead_upstream_answers_502_and_closes_client`) plus their
  raw-socket helpers were REMOVED and upgraded to the S1 integration tests
  (real WS echo fixture + real WS client through the real TLS listener,
  stronger than byte-level 101/raw-echo). Lib count 378 → 376, integration
  74 → 82.
- The route-level strip test (`test_proxy_strips_upgrade_headers_when_websockets_disabled`)
  stays as-is (complementary unit-level assertion) — the new
  `websockets_disabled_strips_upgrade_headers_and_relays_upstream_426`
  covers the through-TLS end-to-end shape (upstream 426 + stripped
  `connection`/`upgrade` + never-101).
- The dead-upstream 502 test keeps the same accounting assertion as the
  removed lib test (permit + in-flight release via `.await_idle`); the
  server does not force-close the (keep-alive-capable) h1 connection after
  a non-upgrade answer, so "clean client close" is asserted as: complete
  well-formed 502 head, no upgrade semantics (no 101), client socket closes
  without error, permit released — no hang.

## Summary

> To be filled on completion

### Added integration tests (`tests/integration_test.rs`)

- `fail2ban_badbots_connect_failregex_keeps_ws_path_lookahead` — S1.5 static
  regression: `deploy/fail2ban/filter.d/reverse-proxy-badbots.conf` must keep
  both the `(PROPFIND|CONNECT)` failregex line and its
  `(?!path=/-/ws\b)` negative lookahead (plus `client_ip=<HOST>` anchoring) —
  guards repo↔dev1 drift from the 2026-10-29 incident.
- `ws_upgrade_tests::h1_upgrade_echoes_websocket_frames_bidirectionally_through_tls_listener`
  — S1(a): 101 relay + three verbatim echo round-trips (2 text + 1 binary)
  through the real TLS listener.
- `ws_upgrade_tests::ws_client_teardown_mid_stream_releases_permit_and_in_flight_slot`
  — S1(b) client direction: live splice, then client drop → `InFlightCounter`
  back to 0 + `ConnectionSemaphore` permit acquirable within 5s.
- `ws_upgrade_tests::ws_upstream_teardown_mid_stream_releases_permit_and_terminates_client`
  — S1(b) upstream direction: 1 echo, upstream drops abruptly, client
  observes stream termination, permit + in-flight released.
- `ws_upgrade_tests::ws_upgrade_to_dead_upstream_answers_502_closes_client_and_releases_resources`
  — S1(c): dead upstream → well-formed 502 head, never a 101, clean close,
  permit/in-flight released.
- `ws_upgrade_tests::websockets_disabled_strips_upgrade_headers_and_relays_upstream_426`
  — S1(d): `enable_websockets = false` → hop-by-hop strip, upstream 426
  relayed verbatim with body proving `connection=false|upgrade=false`, never
  a 101.
- `ws_upgrade_tests::upgrade_request_to_non_ws_route_relays_upstream_status_faithfully`
  — S1(e): upgrade-shaped request to `/plain` on a live upstream → 200
  forwarded faithfully, never 101/501.
- `ws_upgrade_tests::h2_extended_connect_websocket_attempt_resolves_fast_with_default_refusal`
  — C2 interim: real h2-ALPN connection, RFC 8441 extended CONNECT → fast
  (<3s) clean 501, no hang.

### Validation

- `cargo test`: 376 lib + 82 integration + 0 doc, all green (repeated 3× for
  flake check).
- `cargo clippy --all-targets`: clean.
- `cargo update --dry-run`: no implicit bumps; `cargo audit`: clean.
