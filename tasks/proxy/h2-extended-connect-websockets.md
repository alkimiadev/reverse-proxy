---
id: proxy/h2-extended-connect-websockets
name: RFC 8441 h2 extended-CONNECT websocket support (implement; refusal only as documented fallback)
status: completed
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

- [x] Verified write-up in task Notes of how hyper (pinned version) exposes h2 extended-CONNECT requests/upgrades server-side
- [x] `wss://` attempt on an h2-ALPN connection completes the RFC 8441 handshake through the proxy and echoes bidirectionally (integration test)
- [x] Splice code shared with the h1 core (no forked copy-paste implementation); only client-side acquisition differs
- [x] h2 keep-alive/idle watchdog provably does not reap extended-CONNECT streams (test)
- [x] If (and only if) a crate-limitation fallback shipped: refusal is fast and clean, WARN logged, limitation documented (this outcome must be escalated to the operator before merging) — N/A: full implementation landed, no fallback
- [x] `cargo test`, `cargo clippy` pass

## References

- docs/reviews/011-websocket-upgrade-not-supported-self-ban.md — C2, W2, S1.4
- docs/reviews/007-connection-lifecycle-and-deployment-drift.md — keep-alive semantics origin
- src/server.rs (h2 builder branches, `enable_connect_protocol`, idle watchdog)
- RFC 8441 — Bootstrapping WebSockets with HTTP/2

## Notes

### Verified hyper/h2 mechanics (STEP 1, hyper 1.13.1 + h2 0.4.21)

Verified by reading hyper 1.13.1 sources (`src/proto/h2/server.rs`, `ping.rs`,
`upgrade.rs`) plus a throwaway probe (hyper h2 server + raw h2 client over
plain TCP, full bidirectional echo) — PROBE OK. Support is real and complete:

1. **Delivery of extended CONNECT** (`hyper-1.13.1/src/proto/h2/server.rs:278-309`):
   every incoming h2 `CONNECT` request is intercepted in `poll_server`; for
   each one hyper creates a pending upgrade (`crate::upgrade::pending()`) and
   inserts an `OnUpgrade` into the **request extensions**, then maps the
   `h2::ext::Protocol` (the `:protocol` pseudo-header) to a public
   `hyper::ext::Protocol` extension on the request. This happens on the plain
   `http2::Builder::serve_connection` path — **no** `with_upgrades()` variant
   is needed for h2 (that concept is h1-only). `enable_connect_protocol()` is
   what advertises `SETTINGS_ENABLE_CONNECT_PROTOCOL`; both builders already
   call it. Reachability from the axum handler layer is already proven by the
   current handler code (`src/proxy/handler.rs:68` reads the
   `hyper::ext::Protocol` extension through the same
   `TowerToHyperService`/`IdleTrackingService` stack).

2. **Response semantics (RFC 8441)** (`hyper-1.13.1/src/proto/h2/server.rs:487-514`):
   for a CONNECT request, if the handler returns a **2xx** response, hyper:
   - asserts the body is empty (a non-zero content-length is a hard error —
     it resets the stream with INTERNAL_ERROR), a `content-length: 0` header
     is tolerated but warned;
   - sends the response HEADERS with `END_STREAM = false`, keeping the h2
     stream open for DATA;
   - pairs the h2 `SendStream` + `RecvStream` into a byte-stream
     `hyper::upgrade::Upgraded` (`proto/h2/upgrade.rs::pair`), fulfills the
     pending `OnUpgrade`, and executes the upgrade pump task on the executor.
   So the RFC 8441 "successful CONNECT response is 2xx" maps to a plain
   **200 with an empty body** returned by the handler; there is no 101-style
   construct on h2. Any non-2xx is emitted as an ordinary response with a
   normal piped body.

3. **Server-side upgraded stream acquisition**: identical to h1 —
   `hyper::upgrade::on(&mut req)` (the `OnUpgrade` from request extensions)
   resolves to `hyper::upgrade::Upgraded` once the 2xx head is sent. Since it
   is the exact same type the h1 core already splices, the *whole splice
   helper* (`upgrade_h1::splice_upgraded_streams`, `copy_bidirectional` over
   two `Upgraded` values) works unchanged on h2 — only upstream-connect
   negotiation is h1-specific and already shared.

4. **Client side (for tests)**: the raw `h2` crate client sends the extended
   CONNECT (`:method CONNECT`, `:protocol websocket` via
   `h2::ext::Protocol`) with `send_request(req, false)` — `end_of_stream`
   **must be false**, otherwise the client half-closes its send side and
   cannot pump WS frames. After the 2xx, client→server bytes go through
   `SendStream::send_data(.., false)`; server→client bytes surface through
   the returned `Response<RecvStream>` body (`poll_data`), which must
   `flow_control().release_capacity(n)` per frame. The handshake accepts the
   raw tokio `TlsStream` directly (it already implements tokio's IO traits).

5. **Keep-alive / idle interplay** (`hyper-1.13.1/src/proto/h2/ping.rs`):
   - hyper's PING keep-alive is **connection-wide and frame-activity based**:
     `keep_alive_interval` schedules a PING only after an interval of *no
     frames read*; `keep_alive_timeout` fires only while a PING is
     unanswered. Established extended-CONNECT streams record activity through
     the shared `ping::Recorder` (the `H2Upgraded` reader calls
     `record_data`/record path on every DATA frame,
     `proto/h2/upgrade.rs:177`), and any PONG resets the timeout. Conclusion:
     hyper's keep-alive cannot reap an established/quiet-but-answering
     extended-CONNECT stream.
   - **The idle watchdog is the real hazard**: `idle_watchdog` in
     `src/server.rs` watches *request* activity (`IdleState`) and
     `tokio::select!`s against `serve_connection`; firing it drops the h2
     connection state and every open stream mid-splice. Protection: give the
     h2 path its own `SpliceTracker` (previously h1-only, `splices = None` on
     h2) and register a `SpliceGuard` before returning the 200 — the guard
     holds `IdleState::in_flight > 0`, which is exactly what suppresses the
     watchdog (`idle_watchdog` sleeps while `in_flight > 0`), and after
     `serve_connection` returns the connection task now also
     `wait_until_idle()`s (holding the semaphore permit + upgraded counter)
     before ending, shared with the h1 tail.

6. **Teardown**: upstream dies before upgrade completes → `negotiate_h1_upgrade`
   returns `Forward` (or failure); the handler responds with the forwarded
   status or 502/504; hyper's pending upgrade is dropped (OnUpgrade errors) →
   h2 stream reset. Both upgrade futures resolve in the shared spawned splice
   task, and the `SpliceGuard` released via the same shared
   `SpliceTracker`/`drain_upgraded_connections` machinery as h1. Verified in
   tests: permit + FDs released, no early permit drop because the h2 upgrade
   pump (`execute_upgrade`, `proto/h2/server.rs:512`) runs on the tokio
   executor independent of the connection dispatch future, and the connection
   task itself waits on the tracker before dropping anything.

### Implementation-notes

- Upstream request mapping: the h2 extended CONNECT is translated back to the
  RFC 6455 HTTP/1.1 handshake for the (always-h1) upstream: method CONNECT →
  GET, `upgrade: websocket` + `connection: upgrade` re-injected after
  `remove_hop_by_hop`, Host rewritten from `:authority` (existing
  `build_upstream_request` logic), proxy headers injected. Only extended
  CONNECTs with `:protocol` = `websocket` (case-insensitive) are claimed;
  other protocols keep the fast 501 refusal.
- Splice code shared: `upgrade_h1::negotiate_h1_upgrade` (still h1-only by
  nature — the upstream side is always HTTP/1.1),
  `upgrade_h1::splice_upgraded_streams` (the actual `copy_bidirectional` —
  takes two `hyper::upgrade::Upgraded` values, which the h2 server path also
  yields), header re-injection, and the three surrounding helpers
  (`spawn_upgrade_splice`, `build_upgrade_upstream_request`,
  `relay_upstream_non_upgrade_response`, `upgrade_failure_response`) are
  shared between the h1 and h2 claim paths in `src/proxy/handler.rs`; only
  client-side upgrade acquisition (same `OnUpgrade` call, delivered by the
  h2 server path in `claim_h2_upgrade`) and the success response shape (h2:
  fresh 200 empty body; h1: relayed 101 head) differ.

### Discoveries during implementation (additional to step-1 verification)

- **h2 in-flight accounting differs from h1** (h1's connection dispatch
  future completes at the 101 upgrade, so the connection drops `in_flight`
  immediately and holds only the splice tracker; on h2 `serve_connection`
  spans the whole stream lifetime, so `in_flight.count` legitimately stays
  ≥ 1 while a spliced extended-CONNECT stream is live). The graceful-shutdown
  HTTP drain (`drain_in_flight`) is therefore bounded by the operator's
  shutdown timeout for h2 WS connections — bounded, matches "the h2
  connection is live" semantics, and is asserted so in the unit test.
- The `SpliceTracker` is now handed to `ConnectInfoService` on **both** h1
  and h2 connections (`Option` removed), and both branch tails wait on
  `wait_until_idle()` before the connection task ends (permit + upgraded
  counter held for the splice lifetime). The h1 incomplete-message early
  `return` also gained that wait.
- **Test-client gotchas worth recording**: `h2::SendStream` requires
  `reserve_capacity(n)` before `poll_capacity` assignment (a bare
  `capacity()==0 → poll_capacity` loop deadlocks); `h2` client has no
  `graceful_shutdown` (server-only) — tests close via dropping the streams /
  aborting the client connection task.

## Summary

**Step 1 — verification: PASSED (no escalation).** hyper 1.13.1's h2 server
delivers every incoming extended CONNECT as a normal request carrying
`hyper::ext::Protocol` (from the `:protocol` pseudo-header) and an `OnUpgrade`
in request extensions, on the plain `http2::Builder::serve_connection` path
(no h1-style `with_upgrades` needed). A 2xx-with-empty-body handler response
completes RFC 8441: hyper pairs the stream into a byte-level
`hyper::upgrade::Upgraded` exactly like h1. Verified by source reading
(`hyper/src/proto/h2/{server,upgrade,ping}.rs`) plus a throwaway hyper/h2
probe; full write-up in Notes.

**Implementation landed** on branch `task/proxy-h2-extended-connect`:

- `src/proxy/handler.rs`: new `claim_h2_upgrade` (upstream negotiation via the
  shared `negotiate_h1_upgrade`, CONNECT→GET/upgrade-header re-injection,
  RFC 8441 success = relay of a fresh `200` empty body, splice via the shared
  `splice_upgraded_streams` + same `SpliceGuard`/`InFlightCounter` machinery).
  Four helpers shared with the h1 path (`spawn_upgrade_splice`,
  `build_upgrade_upstream_request`, `relay_upstream_non_upgrade_response`,
  `upgrade_failure_response`). Only `:protocol: websocket` is claimed;
  non-websocket protocols (and CONNECT without `:protocol`) keep the existing
  fast 501/405 refusals.
- `src/server.rs`: `SpliceTracker` now also on the h2 path; both branch tails
  `wait_until_idle()` before the connection task ends; h1 incomplete-message
  early-return also waits.
- Tests: lib 384 passed (2 new claim/refusal unit tests + `h2_spliced_stream_
  survives_idle_and_keepalive_while_exchanging_frames` with 200 ms idle
  timeout proving the watchdog + hyper keep-alive do not reap the stream);
  integration 84 passed (replaced the h2 fast-refusal test with a full
  RFC 8441 WS echo over tokio-tungstenite framing on both ends through the
  proxy, plus the dead-upstream fast-502 claim test and the non-websocket-501
  refusal test). `cargo clippy --all-targets` and `cargo build --release`
  clean.

Files changed: `src/proxy/handler.rs`, `src/server.rs`,
`tests/integration_test.rs`, `tests/helpers/ws_fixture.rs`
(helpers genericized over the WS stream), task file.
