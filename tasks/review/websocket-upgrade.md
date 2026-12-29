---
id: review/websocket-upgrade
name: Review websocket upgrade implementation before rollout
status: completed
depends_on: [proxy/h2-extended-connect-websockets, integration/ws-upgrade-tests, proxy/ws-connection-accounting]
scope: narrow
risk: low
impact: phase
level: review
---

## Description

Quality checkpoint after the websocket work unit (`proxy/ws-toggle-refusal`,
`proxy/ws-h1-upgrade-core`, `proxy/ws-connection-accounting`,
`proxy/h2-extended-connect-websockets`, `integration/ws-upgrade-tests`)
before the unit is considered rollout-ready. Review #011 fixes touch the
most failure-prone area of the proxy (connection lifecycle, teardown, FD
accounting) and directly interact with review #007/#009 families — a
merging-point review is warranted here.

## Acceptance Criteria

- [x] Implementation matches review #011 C1/C2 with the operator's Option A decision (no TCP-splice remnants, no dead code from the toggle skeleton)
- [x] C1 constraints all verified in the final state: Host rewrite on upgrade path, no body-cap interaction, bounded drain for upgraded streams, timeout exemption post-101
- [x] Teardown paths are airtight: every upgrade path (success, non-101, dead upstream, h2 refusal) releases FDs/permits and cannot hang; no path leaves an orphaned splice task
- [x] Test coverage matches review #011 S1 items 1–5 (or deviations are justified and recorded)
- [x] h2 RFC 8441 outcome documented per `proxy/h2-extended-connect-websockets` (implemented, or fallback escalated and accepted)
- [x] Config surface (`enable_websockets`, any caps) consistent with docs/architecture/config.md; config docs updated
- [x] `cargo test`, `cargo clippy` clean; release build verified
- [x] Rollout checklist appended to this task's Summary: deployment procedure (review #007 migration list), production verification steps (wss handshake, polling-loop disappearance, no `/-/ws` 405s, fail2ban stable 24h, badbots lookahead retained per review #011 step 6)

## References

- docs/reviews/011-websocket-upgrade-not-supported-self-ban.md — C1, C2, W2, S1, S2
- docs/reviews/007-connection-lifecycle-and-deployment-drift.md, docs/reviews/009-fix-never-deployed-and-streaming-body-bug.md — adjacent families to re-check for regressions

## Notes

> Review performed 2026-12-29 on the merged unit (`ws-toggle-refusal` →
> `ws-h1-upgrade-core` → `ws-connection-accounting` →
> `h2-extended-connect-websockets` → `integration/ws-upgrade-tests`):
>
> - **Option A verified clean**: no Option B/TCP-splice remnants (no peek /
>   pre-hyper code paths); the only dead toggle-skeleton artifact removed
>   during the review pass was the unused `UpgradeHandshake::is_101` accessor.
> - **C1 constraints**, final state: Host rewrite applies through the same
>   `build_upstream_request` (asserted on the upstream wire head —
>   `toggle_on_*` tests and the e2e echo fixture); spliced bytes never pass
>   through the axum body-limit layer (no `limit_bytes` interaction, by
>   construction: the splice is a post-101 `copy_bidirectional` between two
>   `hyper::upgrade::Upgraded` streams); h1 upgraded streams are excluded
>   from the generic shutdown drain and get the fixed 5s
>   `UPGRADED_DRAIN_GRACE_SECS` grace; connect/request timeouts bracket only
>   the handshake (post-101 splice is exempt — exercised by the 2-idle-window
>   frame exchange in both e2e tests).
> - **h2 accounting deviation assessed as sound and now documented**:
>   `serve_connection` on h2 spans the whole extended-CONNECT stream
>   lifetime, so a live h2 websocket keeps `in_flight_connections` ≥ 1 — the
>   generic drain waits up to `shutdown_timeout_secs`, bounded, then the 5s
>   upgraded grace applies. Semaphore permit + `upgraded_connections` are
>   held through the splice lifetime on both h1 and h2 (`wait_until_idle`
>   tails in both branches of `serve_https_listener`; e2e-asserted). This
>   h1/h2 divergence was missing from `docs/architecture/operations.md`;
>   the review pass added it to the shutdown-sequence description.
> - **Teardown map** (path → test): h1 101 success → splice ends on either
>   end dropping (`ws_client_teardown_mid_stream_releases_permit_and_in_
>   flight_slot`, `h1_spliced_stream_survives_idle_and_header_timeouts_...`
>   e2e); h1 non-101 → forwarded response, no guard/splice
>   (`toggle_on_upgrade_non_101_forwarded_with_hop_by_hop_cleaned`,
>   `upgrade_request_to_non_ws_route_relays_upstream_status_faithfully`,
>   `websockets_disabled_strips_upgrade_headers_and_relays_upstream_426`);
>   dead upstream h1 → 502/504, no guard, no splice
>   (`ws_upgrade_to_dead_upstream_answers_502_closes_client_and_releases_
>   resources`, `upgrade_request_claimed_when_websockets_enabled_reaches_
>   dead_upstream_502`, `upgrade_h1` unit tests for connect-timeout/dead
>   port); dead upstream h2 → fast 502
>   (`h2_extended_connect_websocket_to_dead_upstream_resolves_fast_with_502`);
>   h2 refusal → 501/405, no resources
>   (`h2_extended_connect_non_websocket_protocol_refused_fast_with_501`,
>   `connect_request_refused_with_405_when_websockets_enabled`,
>   `h2_extended_connect_non_websocket_protocol_refused_with_501`); mid-splice
>   drop → guard dropped when `copy_bidirectional` ends, one-sided
>   handshake failures covered by the `(Err, _)`/`(_, Err)` branches of
>   `spawn_upgrade_splice` (`ws_upstream_teardown_mid_stream_...`); h2
>   mid-splice close → permit + counter release e2e-asserted
>   (`h2_spliced_stream_survives_idle_and_keepalive_...`,
>   `h2_extended_connect_websocket_completes_rfc8441_handshake_and_echoes`).
> - **S1 5 deviation recorded** in review #011: item 5 is an in-repo
>   file-content guard on the badbots failregex (lookahead + anchors), not a
>   running `fail2ban-regex` mirror; behavioral checks remain the 2026-10-29
>   dev1 `fail2ban-regex` verification.
> - **S2 deviations recorded** in review #011: per-site toggle (not global)
>   and default `false` (not "true once C1 lands") — the flip is the
>   documented rollout step. Refusal WARN implemented with 60s host+path
>   coalescing (memory-bounded 4096 entries).

## Summary

**Verification counts**: `cargo test` → lib **384 passed**, integration
**84 passed** (0 failed/ignored; matches baseline); `cargo clippy
--all-targets -- -D warnings` clean (after removing the one dead toggle
skeleton artifact, `UpgradeHandshake::is_101`); `cargo build --release`
clean; `cargo audit` clean (1698 advisories loaded, 0 hits across 307
lockfile crates). Review #011 flipped to `status: resolved` with
per-finding disposition updates (C1/C2/W1–W3/S1–S3, fix-sequence closeout).
Deviations recorded inline in review #011: S1.5 landed as an in-repo
file-content guard on the failregex rather than a running `fail2ban-regex`
mirror; S2 `enable_websockets` is per-site and ships with default `false`
(review said "default true once C1 lands") — the deliberate posture is
behavior-identical config until the operator flips it during rollout
(below), and the flip is a config change via admin reload, not a restart.

## REVIEW #011 ROLLOUT CHECKLIST

### Phase 0 — preconditions (review #007 "Recommended Migration Sequence", all steps already required for any deploy of HEAD)

1. Build/ship image from the merge of this unit (post-`e9e52f2` line).
2. Migrate config per review #007:
   - `admin_socket_path` → `admin_key_path = "/etc/reverse-proxy/admin-key"`
     (or `""` to disable admin endpoints);
   - `openssl rand -hex 32 > /etc/reverse-proxy/admin-key && chmod 600
     /etc/reverse-proxy/admin-key`;
   - admin-key volume mount added, `/run/reverse-proxy` mount removed from
     docker-compose;
   - `connection_idle_timeout_secs = 60`, `max_connections = 1024` present;
   - `docker-compose` `ulimits.nofile = 8192` (WS FD accounting: 2 FDs per
     active websocket — see
     `operations.md#upgraded-websocket-connection-accounting`).
3. Update logrotate: `postrotate` + `kill -USR1 $(pidof reverse-proxy)`
   (review #007 W1).
4. Deploy: `docker compose up -d` (restart — bind/TLS/static fields only
   change at restart).

### Phase 1 — enable and verify websockets

5. **`enable_websockets` flip = config change, no restart**: add
   `enable_websockets = true` to the Gitea site entry and apply via
   `curl -X POST -H "Authorization: Bearer $ADMIN_KEY"
   http://127.0.0.1:9900/admin/reload`.
6. **wss handshake**: in a browser confirm
   `wss://git.alk.dev/-/ws` completes (Gitea UI notification bell goes
   live). With browser devtools confirm the WS frames the tab uses are on
   h2/ALPN (RFC 8441) — and spot-check an h1-originated client if possible.
7. **Polling-loop disappearance**: `grep 'user/stopwatches\|notifications/new'
   /var/log/reverse-proxy/access.log` — the ~10s per-tab cadence must stop
   for active websocket sessions (may persist for tabs on h1-only paths or
   pre-flip reload states; compare rate before/after).

### Phase 2 — regression / noise checks

8. **No `/-/ws` 405s**: after step 5,
   `grep 'CONNECT /-/ws status=405' /var/log/reverse-proxy/access.log` must
   go silent (remaining 426/405 shapes, if any, should be from clients that
   cannot negotiate — investigate rather than ignore). Refusals now also
   appear as coalesced `UPGRADE_REFUSED` WARNs (one per host+path per
   minute) if `enable_websockets` is ever off — expected only for
   non-websocket `:protocol` after the flip.
9. **fail2ban stable 24h**: watch `reverse-proxy-badbots` (and all other
   reverse-proxy jails) over 24h after rollout — no self-ban class events;
   `fail2ban-client status reverse-proxy-badbots` must stay clean of
   operator IPs.
10. **badbots lookahead retained (review #011 step 6)**: confirm dev1's live
    `/etc/fail2ban/fail2ban.d|filter.d reverse-proxy-badbots` filter still
    carries the `(?!path=/-/ws\b)` lookahead (the in-repo test
    `fail2ban_badbots_connect_failregex_keeps_ws_path_lookahead` guards the
    repo copy; verify the deployed copy matches after deploy) and re-run the
    two `fail2ban-regex` checks from the 2026-10-29 write-up.

### Phase 3 — service health after the flip

11. `/admin/status`: `upgraded_connections` > 0 during open sessions;
    `in_flight_connections` reflects h1/h2 per the documented divergence;
    check `days_to_expiry` and no new `last_acme_error`.
12. Restart drill: `systemctl restart reverse-proxy` (or `docker compose
    restart`) while a websocket is open must complete within
    `shutdown_timeout_secs` + ~5s (upgraded grace), no lingering FDs
    (`/proc/$(pidof reverse-proxy)/fd` empty after exit).
