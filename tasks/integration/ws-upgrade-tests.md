---
id: integration/ws-upgrade-tests
name: WS echo fixture + integration tests for upgrade passthrough
status: pending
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

## Summary

> To be filled on completion
