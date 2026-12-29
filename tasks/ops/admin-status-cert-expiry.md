---
id: ops/admin-status-cert-expiry
name: Expose cert expiry + ACME renewal health on /admin/status; error on silent renewal stop
status: pending
depends_on: [tls/chain-hygiene]
scope: narrow
risk: low
impact: component
level: implementation
---

## Description

Cheap mitigations for [review #013 W3](../../../docs/reviews/013-tls-health-certh-findings.md)
(ACME renewal failure modes):

1. **`days_to_expiry` + last ACME event on `/admin/status`**
   (`src/admin/handler.rs`): the proxy knows the active leaf certificate;
   read the served leaf's `not_after` (from the resolved cert, shared with
   the knowledge introduced by `tls/chain-hygiene`) and report
   `days_to_expiry`. Also surface the last ACME event kind/timestamp the
   proxy observed (order success / order error / renewal), so external
   monitoring can alert on cert-pipeline stalls without log scraping.
   This closes the "log line is our only signal" gap. Admin endpoints live
   on the health-check port and are bearer-token protected (empty
   `admin_key_path` disables them — they must remain harmless/no-op when
   disabled).
2. **Renewal-loop silent stop (W3a)**: if `state.next()` yields `None` in
   `src/tls/acme.rs:153-158`, the renewal loop ends and renewals stop
   forever, silently. Log at ERROR with explicit wording, record a lasting
   "renewal stopped" state that `/admin/status` reflects, and treat it as
   actionable (this is a state external monitoring must be able to detect
   via the status endpoint's fields).
3. **Persistent Order errors (W3b)**: per-order warnings already exist;
   additionally record `last_acme_error` (kind + timestamp) so a stalled
   pipeline is distinguishable from a healthy one via `/admin/status`.

## Acceptance Criteria

- [ ] `/admin/status` response includes `days_to_expiry`, `last_acme_event` (kind + timestamp), `last_acme_error` (nullable), and `renewal_active` (false when the stream ended)
- [ ] `state.next()` → `None` produces an ERROR log and flips the persisted renewal-stopped state (unit-testable)
- [ ] Status fields degrade gracefully with no admin key / disabled admin path (existing gating preserved)
- [ ] Test coverage following the existing admin-endpoint test pattern (`reqwest` + Bearer token)
- [ ] `cargo test`, `cargo clippy` pass

## References

- docs/reviews/013-tls-health-certh-findings.md — W3
- src/tls/acme.rs (`state.next()` loop), src/admin/handler.rs
- docs/architecture/operations.md — status endpoint documentation

## Notes

> To be filled by implementation agent

## Summary

> To be filled on completion
