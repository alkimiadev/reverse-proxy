---
id: ops/admin-status-cert-expiry
name: Expose cert expiry + ACME renewal health on /admin/status; error on silent renewal stop
status: completed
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

- [x] `/admin/status` response includes `days_to_expiry`, `last_acme_event` (kind + timestamp), `last_acme_error` (nullable), and `renewal_active` (false when the stream ended)
- [x] `state.next()` → `None` produces an ERROR log and flips the persisted renewal-stopped state (unit-testable)
- [x] Status fields degrade gracefully with no admin key / disabled admin path (existing gating preserved)
- [x] Test coverage following the existing admin-endpoint test pattern (`reqwest` + Bearer token)
- [x] `cargo test`, `cargo clippy` pass

## References

- docs/reviews/013-tls-health-certh-findings.md — W3
- src/tls/acme.rs (`state.next()` loop), src/admin/handler.rs
- docs/architecture/operations.md — status endpoint documentation

## Notes

> Filled by implementation agent.

**How leaf `not_after` is accessed per TLS mode** — both paths reuse the leaf
knowledge introduced by `tls/chain-hygiene`:

- **Manual mode**: the server chain is loaded and trimmed once at startup
  (`tls/config.rs::build_manual_server_config`). The leaf is `certs[0]`
  (trimming only drops trailing certs, never the leaf); `record_leaf_expiry`
  parses it with the existing DER helper (`tls/der.rs
  ::parse_certificate_fields`, reused by `check_leaf_expiry`) and records
  `not_after` as unix seconds.
- **ACME mode**: the `ChainTrimmingCertResolver` (`tls/chain.rs`) wraps the
  rustls-acme resolver and already fingerprints every resolved
  `CertifiedKey`. On a fingerprint change (new cache entry), it now also
  records the leaf's `not_after` into `TlsCertHealth` (kept `Option`
  so the wrapper stays usable without observations, e.g. in unit tests).
  Consequence: `days_to_expiry` is `null` until the resolver has served at
  least one chain (first handshake after a cert is deployed) — recorded in
  operations.md.

**State-sharing pattern** — new `src/tls/cert_health.rs`:

- `TlsCertHealth` follows the existing idioms: `ArcSwap<Option<i64>>` for the
  leaf `not_after` (same lock-free read style as in-flight config), an
  `AtomicBool` for `renewal_active` (same style as `InFlightCounter` in
  `server.rs`), and `std::sync::Mutex<Option<AcmeEventInfo>>` for the
  last-event/last-error records (same short-critical-section style as the
  trim cache in `chain.rs`). One `Arc<TlsCertHealth>` instance is created
  unconditionally in `main.rs`, passed to every `setup_tls()` call (all
  listeners share it), and attached to `AdminState` when admin is enabled.
- `/admin/status` reads a snapshot of all four fields per request; when admin
  is disabled the `AdminState` is simply never built (existing 404 gating is
  untouched), while TLS observation continues regardless.
- `spawn_acme_state` gained the handle: sets `renewal_active=true` at spawn,
  records event kinds (`deployed_cached_cert`, `deployed_new_cert`,
  `cert_cache_store`, `account_cache_store`) and error kinds
  (`cert_cache_load`, `account_cache_load`, `cert_cache_store`,
  `account_cache_store`, `cached_cert_parse`, `order`, `new_cert_parse`)
  with unix timestamps, and on `state.next() → None` calls
  `handle_renewal_stream_end` which emits the ERROR log ("...renewal has
  stopped and will not resume until the process is restarted") and flips the
  lasting `renewal_active=false` state. `EventError::Order` additionally
  records `last_acme_error="order"` (W3b).

**Scope discipline**: no changes to `src/server.rs` or `src/proxy/*`; wiring
needed `src/main.rs` (signature of the existing `setup_tls` call) — no
changes required in excluded files.

## Summary

> Filled on completion.

Implemented in `src/tls/cert_health.rs` (new), `src/tls/acme.rs`,
`src/tls/chain.rs`, `src/tls/config.rs`, `src/tls/acceptor.rs`,
`src/admin/handler.rs`, `src/main.rs` (wiring), plus docs and tests.

Verification evidence:

- `cargo test`: **lib 357 passed** (baseline 348; +9: 5 unit tests in
  `tls/cert_health.rs` incl. `days_to_expiry` math and garbage-parse
  tolerance; 2 in `tls/acme.rs`
  (`renewal_stream_end_logs_error_and_flips_lasting_state` — asserts the
  ERROR wording and the lasting `renewal_active=false` flip via a captured
  tracing layer — and `acme_events_and_errors_are_recorded_in_state`; 2
  HTTP-level tests in `src/health.rs`:
  `test_admin_status_reports_cert_expiry_and_acme_fields` and
  `test_admin_status_cert_fields_degrade_when_no_cert_observed`), **integration 73 passed** (baseline 72; +1: `admin_status_reports_cert_expiry_and_acme_fields` in `tests/integration_test.rs`, reqwest + Bearer token
  against the bound health listener).
- `cargo clippy --all-targets`: clean (no warnings).
- Existing gating verified by unchanged tests: admin disabled → `/admin/*`
  still 404 (`test_admin_disabled_returns_404`), wrong/missing token → 401.
- No new dependencies; existing rcgen/tracing-subscriber/reqwest used for
  tests.
