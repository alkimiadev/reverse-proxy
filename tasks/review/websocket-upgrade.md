---
id: review/websocket-upgrade
name: Review websocket upgrade implementation before rollout
status: pending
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

- [ ] Implementation matches review #011 C1/C2 with the operator's Option A decision (no TCP-splice remnants, no dead code from the toggle skeleton)
- [ ] C1 constraints all verified in the final state: Host rewrite on upgrade path, no body-cap interaction, bounded drain for upgraded streams, timeout exemption post-101
- [ ] Teardown paths are airtight: every upgrade path (success, non-101, dead upstream, h2 refusal) releases FDs/permits and cannot hang; no path leaves an orphaned splice task
- [ ] Test coverage matches review #011 S1 items 1–5 (or deviations are justified and recorded)
- [ ] h2 RFC 8441 outcome documented per `proxy/h2-extended-connect-websockets` (implemented, or fallback escalated and accepted)
- [ ] Config surface (`enable_websockets`, any caps) consistent with docs/architecture/config.md; config docs updated
- [ ] `cargo test`, `cargo clippy` clean; release build verified
- [ ] Rollout checklist appended to this task's Summary: deployment procedure (review #007 migration list), production verification steps (wss handshake, polling-loop disappearance, no `/-/ws` 405s, fail2ban stable 24h, badbots lookahead retained per review #011 step 6)

## References

- docs/reviews/011-websocket-upgrade-not-supported-self-ban.md — C1, C2, W2, S1, S2
- docs/reviews/007-connection-lifecycle-and-deployment-drift.md, docs/reviews/009-fix-never-deployed-and-streaming-body-bug.md — adjacent families to re-check for regressions

## Notes

> To be filled by implementation agent

## Summary

> To be filled on completion
