---
id: proxy/ws-connection-accounting
name: Upgraded-connection accounting, drain policy, and timeout/FD-budget semantics
status: completed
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

> Filled by implementation agent (2026-12-29).

### 1. Accounting wiring (S3)

Chose **counter extension over a parallel counter**: `InFlightCounter` gained a
second atomic (`upgraded`) so one object tracks both lifecycle counters
(`count()` = generic in-flight connections, `upgraded_count()` = live splices).
The `SpliceTracker` (the lifecycle anchor) received the counter handle at
construction (`SpliceTracker::new(idle_state, Option<Arc<InFlightCounter>>)`);
`SpliceGuard::register()/drop()` bump the global upgraded counter alongside the
per-connection `IdleState.in_flight` and the per-connection watch channel —
SpliceTracker semantics (who registers, watch-based drain, guard drop) are
unchanged. `serve_https_listener`'s signature is untouched (the tracker gets
the counter from the `in_flight` handle it already receives), which keeps the
test harness helpers in `tests/integration_test.rs` building — important
because another agent is concurrently adding WS integration tests on that
file.

`AdminState` gained a `connection_counters: Arc<InFlightCounter>` field and
`/admin/status` now reports both `in_flight_connections` and
`upgraded_connections`. (The task premise said in_flight was already reported;
it was not — this commit adds both.)

### 2. Shutdown drain policy decision

Chosen: **exclude-then-short-grace** (a combination of the task's suggested
"exclude-then-close" and "short fixed grace"):

- The h1 connection task now drops its generic `InFlightGuard` as soon as
  `serve_connection_with_upgrades` completes; the splice lifetime is accounted
  only under `upgraded_count()`. Ordinary in-flight HTTP drain
  (`drain_in_flight`, bounded by `shutdown_timeout_secs=30`) is therefore
  structurally immune to long-lived websockets.
- Upgraded connections get a **separate fixed 5 s grace**
  (`UPGRADED_DRAIN_GRACE_SECS`, `drain_upgraded_connections`), run after the
  HTTP drain. On expiry the remaining splices are force-closed by process exit
  (drops the splice tasks / both sockets). 5 s is deliberate: websockets are
  interactive UI streams that clients close or reconnect immediately across a
  restart (Gitea UI reconnects on socket drop), so a long grace adds restart
  latency without benefit.
- Rationale for not choosing force-close-only or long grace: force-closing at
  shutdown-broadcast time would cut streams mid-message at the very first
  step; the 5 s window gives in-flight frames a chance to settle and clients
  to reconnect while keeping worst-case shutdown latency at
  `shutdown_timeout + 5 s`.

Documented in `docs/architecture/operations.md` (Shutdown Sequence) and
`docs/architecture/config.md` (`shutdown_timeout_secs` row).

### 3. FD-budget / `max_upgraded_connections` decision

Chosen: **no dedicated `max_upgraded_connections` cap — documented rationale**
(full write-up in `docs/architecture/operations.md` §
"Upgraded (websocket) connection accounting", linked from config.md's
`max_connections` row). Short form: each splice costs one `max_connections`
slot (client FD, held for splice lifetime — proven by e2e test) plus one
dedicated upstream FD, so the all-WS worst case is ~2 × max_connections FDs;
at the recommended baselines (nofile 8192, max_connections 800–1024) that is
~2.2k FDs, well under half the limit — headroom is **not** trivially
exhausted. The only exposure is a Docker-default `nofile=1024` deployment
packing `max_connections` near the budget-check boundary, which is precisely
the condition `warn_if_default_nofile` warns about at startup. A dedicated
static cap would add a StaticConfig field, validation, and a mid-handshake
enforcement point for a limit the existing semaphore + FD-budget check
already bind. `upgraded_connections` on `/admin/status` gives operators the
runtime signal to raise nofile / lower max_connections if a deployment
approaches the ceiling.

## Summary

> Filled on completion (2026-12-29, commit `proxy/ws-connection-accounting`).

**Files changed**: `src/server.rs` (counter extension, tracker plumbing,
h1 guard exclusion, drain policy), `src/main.rs` (wiring, drain sequence),
`src/admin/handler.rs` (`in_flight_connections` + `upgraded_connections` on
`/admin/status`), `src/health.rs` (test fixture + new status test),
`tests/integration_test.rs` (two one-line `AdminState` literal fixes required
by the new field), `docs/architecture/operations.md`, `docs/architecture/config.md`.

**Verification evidence (empirical tests)**:

- `server::tests::h1_spliced_stream_survives_idle_and_header_timeouts_while_exchanging_frames`
  — W2 (a): a spliced stream exchanging frames across **15 frames + 800 ms
  silent window** (4 × an aggressive 200 ms `connection_idle_timeout`, which
  is also the `header_read_timeout`) keeps echoing, keeps its semaphore
  permit, and is counted as 1 upgraded / 0 in-flight. Proves hyper is out of
  the loop post-101 and the idle watchdog/header timeout cannot reap active
  splices.
- `server::tests::h1_upgrade_e2e_replies_101_and_splices_bidirectionally`
  (extended) — S3: during splice, `in_flight.count()==0` (generic exclusion),
  `upgraded_count()==1`; after teardown both return to 0 and the permit is
  released.
- `server::tests::drain_upgraded_returns_immediately_when_no_splices`,
  `drain_upgraded_unblocks_as_soon_as_splices_release`,
  `drain_upgraded_expires_after_grace_with_live_splice` — AC2: new policy
  path is bounded and documented (5 s default; unit tests exercise
  immediate/idle, release-unblock, and grace-expiry behavior).
- `server::tests::ordinary_http_drain_is_not_blocked_by_live_upgraded_connections`
  — AC2 ordinary-drain non-regression: a live splice does not consume the
  generic `drain_in_flight` window.
- `health::tests::test_admin_status_reports_connection_counters` — AC1:
  real HTTP request with Bearer token against the health listener asserts
  `upgraded_connections` and `in_flight_connections` on `/admin/status`
  (existing-admin-endpoint-pattern test in src, deliberately not placed in
  `tests/integration_test.rs` to avoid the concurrent WS-test branch).
- Existing splice-tracker test extended to assert the global counter.
