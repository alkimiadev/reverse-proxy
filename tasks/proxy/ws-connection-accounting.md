---
id: proxy/ws-connection-accounting
name: Upgraded-connection accounting, drain policy, and timeout/FD-budget semantics
status: pending
depends_on: [proxy/ws-h1-upgrade-core]
scope: narrow
risk: medium
impact: component
level: implementation
---

## Description

Close out [review #011](../../../docs/reviews/011-websocket-upgrade-not-supported-self-ban.md)
W2 and S3 once spliced streams exist. Three concerns:

1. **Observable accounting (S3)**: expose `upgraded_connections` alongside
   `in_flight_connections` on `/admin/status` (admin handler already reports
   lifecycle counters). This makes the post-rollout payoff measurable
   (polling-loop share drops as upgrades succeed).
2. **Shutdown drain policy**: today `drain_in_flight` is timeout-bounded
   (`src/server.rs:527-541`), so long-lived websockets exhaust the grace
   period on *every* restart — the drain always hits the timeout path.
   Restructure so upgraded connections are tracked under their own counter
   and get a deliberate, separate drain policy (choose and document: e.g.
   short fixed grace for upgraded streams, force-close after N seconds, or
   exclude-then-close). Ordinary in-flight HTTP drain behavior must not
   regress.
3. **Timeout / keep-alive semantics verification (W2)**: confirm empirically
   (tests, not just reading code) that:
   - h1: the connection idle watchdog and `header_read_timeout` do not reap
     spliced streams (hyper is out of the loop post-upgrade — verify the
     task/lifecycle claim that the upgraded IO survives
     `serve_connection_with_upgrades` completing, since the splice runs
     inside the connection task that owns the semaphore permit)
   - `max_connections` semaphore: every WS costs a full TCP-connection
     slot; evaluate whether a dedicated `max_upgraded_connections` cap is
     needed for the FD budget (review #007's budget arithmetic), or whether
     the existing single semaphore + docs suffices. Implement the dedicated
     cap if under-budget headroom is trivially exhausted; otherwise document
     the accounting decision in config docs and this task's Summary.

## Acceptance Criteria

- [ ] `upgraded_connections` visible on `/admin/status` (and covered by an existing-admin-endpoint-pattern test)
- [ ] Shutdown with live upgraded connections: drain completes on the new policy path (bounded, documented duration), not the generic 30s timeout; ordinary requests still drain as before
- [ ] Test proves idle watchdog / timeouts do not kill a long-lived spliced stream that is actively exchanging frames
- [ ] FD-budget decision implemented or documented (either a `max_upgraded_connections` cap with tests, or a written accounting rationale in docs/architecture)
- [ ] `cargo test`, `cargo clippy` pass

## References

- docs/reviews/011-websocket-upgrade-not-supported-self-ban.md — W2, S3
- docs/reviews/007-connection-lifecycle-and-deployment-drift.md — origin of InFlightCounter/drain family
- src/server.rs (`drain_in_flight`, idle watchdog), src/admin/handler.rs, src/config/fd_budget.rs

## Notes

> To be filled by implementation agent

## Summary

> To be filled on completion
