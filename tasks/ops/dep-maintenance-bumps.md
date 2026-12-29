---
id: ops/dep-maintenance-bumps
name: Same-line dependency refresh (hyper stack, tower, clap, et al.)
status: completed
depends_on: [ops/dep-security-bumps, tls/pemfile-migration]
scope: narrow
risk: low
impact: phase
level: implementation
---

## Description

Second maintenance commit of [review #012 S1](../../../docs/reviews/012-dependency-staleness-and-rustsec-audit.md):
refresh the safe same-line (patch/minor-within-line) staleness after the
security bumps and the pemfile migration have settled the Cargo graph.
Nothing here is advisory-driven; it exists so staleness doesn't accumulate
between review passes.

Target pins (verify latest-in-line at execution time):

- `hyper` =1.6.0 → latest 1.x (≈1.13.x)
- `hyper-util` =0.1.17 → latest 0.1.x
- `http-body` / `http-body-util` → latest 1.x-line
- `hyper-rustls` =0.27.9 → latest 0.27.x
- `tokio-rustls` =0.26.2 → latest 0.26.x
- `rustls-native-certs` =0.8.1 → latest 0.8.x
- `rustls-pki-types` → latest 1.x
- `tower` =0.5.2 → latest 0.5.x
- `tracing` =0.1.41 → latest 0.1.x
- `thiserror` =2.0.18 → latest 2.x
- `arc-swap` =1.7.1 → latest 1.x
- `clap` =4.6.1 → latest 4.6.x
- `futures` =0.3.31 → latest 0.3.x
- `serde` =1.0.228 → latest 1.0.x
- dev-deps: `tokio-stream` latest 0.1.x, `reqwest` latest 0.12.x, `tempfile` latest 3.x

Explicitly NOT bumped (breaking 0.x minor tier, deferred per review #012):
`rustls-acme` 0.13–0.16, `reqwest` 0.13, `rcgen` 0.14, `rand` 0.10,
`sha2` 0.11, `signal-hook` 0.4, `toml` 1.x, `sd-notify` 0.5. `axum` 0.8.9
is already latest — leave as-is.

Note: hyper minor bumps between 1.6 → 1.13 are the only ones with real
behavioral surface (client/server conn changes relevant to the websocket
upgrade work in `proxy/ws-h1-upgrade-core`); land this before starting
websocket implementation so the WS work is built against the final hyper
pin. That is why this task depends on the pemfile migration, not just the
security bumps.

## Acceptance Criteria

- [ ] All listed pins moved to latest in-line versions (no deferred-tier crate touched)
- [ ] `cargo test` passes (unit + integration)
- [ ] `cargo clippy` clean
- [ ] `cargo build --release` succeeds
- [ ] `cargo audit` still reports no open advisories

## References

- docs/reviews/012-dependency-staleness-and-rustsec-audit.md — S1
- tasks/ops/dep-security-bumps.md — first commit of the pair

## Notes

> To be filled by implementation agent

### Final pins (verified latest-in-line on crates.io at execution time, 2026-12-29)

| Crate | Before | After |
|---|---|---|
| `hyper` | =1.6.0 | =1.13.1 |
| `hyper-util` | =0.1.17 | =0.1.22 |
| `http-body` | =1.0.1 | =1.1.0 |
| `http-body-util` | =0.1.3 | =0.1.5 |
| `hyper-rustls` | =0.27.9 | =0.27.11 |
| `tokio-rustls` | =0.26.2 | =0.26.6 |
| `rustls-native-certs` | =0.8.1 | =0.8.5 |
| `rustls-pki-types` | =1.12.0 | =1.16.0 (satisfies tls/pemfile-migration ≥1.16.0 preference) |
| `tower` | =0.5.2 | =0.5.3 |
| `thiserror` | =2.0.18 | =2.0.27 |
| `arc-swap` | =1.7.1 | =1.9.5 |
| `clap` | =4.6.1 | =4.6.10 |
| `futures` | =0.3.31 | =0.3.34 |
| `serde` | =1.0.228 | =1.0.230 |
| dev-dep `tokio-stream` | =0.1.17 | =0.1.19 |
| dev-dep `reqwest` | =0.12 | =0.12.28 (latest 0.12.x; 0.13 is deferred tier) |
| dev-dep `tempfile` | =3.20 | =3.27.0 |

`tracing` was already =0.1.45 (latest 0.1.x) from the security-bumps commit —
no change needed. `axum` left at =0.8.9 per spec. Locked transitive deps were
refreshed to latest compatible (`cargo update`); `cargo update --dry-run`
afterwards reports 0 re-locks, with the 11 unchanged-behind-latest being
exactly the deferred 0.x-minor tier (`rustls-acme` 0.12.1, `toml` 0.8.23,
`rcgen` 0.13, `rand` 0.9.5, `sha2` 0.10.9, `signal-hook` 0.3.18,
`sd-notify` 0.4.6, etc.).

### Hyper 1.6 → 1.13 behavior notes (for proxy/ws-h1-upgrade-core)

- Full build, clippy, and tests pass with **zero call-site changes** — the
  client/server conn and `upgrade`/`Received`-connection surface used here
  (`hyper_util::client::legacy`, `hyper::upgrade::OnUpgrade`,
  `http_body_util::combinators::BoxBody`) is API-stable across 1.6–1.13.
- The bump is purely additive on the WS-relevant surface (streaming /
  conn-level fixes upstream); the WS core can be built directly against
  =1.13.1 without a compatibility shim.
- No changes needed to `src/proxy/handler.rs` header/body handling: hyper 1.13
  still uses the same `Incoming` body type and http1 builder flags.

### Deviation: one pre-existing flaky test fixed (timing harness only)

`server::tests::idle_watchdog_rechecks_after_short_sleep_when_partially_idle`
was already flaky on main (fails ~40% when run standalone there, e.g. waking
at 59.39ms against its `>= 60ms` assertion): `thread::sleep(40ms)` always
oversleeps, so the watchdog's remaining time is strictly below 60ms and the
assertion sat on a ~1ms timing boundary. Not caused by this bump (pure tokio
timer, no hyper involvement). Test-only fix: the lower bound now asserts
total idle (measured from before `IdleState::new()`) `>= timeout`, matching
the test's actual intent ("watchdog does not fire before the full idle
window across a partial idle"); the upper bound is unchanged. No product
code touched.

## Summary

> To be filled on completion

Completed on branch `task/ops-dep-maintenance-bumps` (2026-12-29). All listed
pins moved to latest in-line (see Notes table); no deferred-tier crate
touched; axum left at 0.8.9. Diff: `Cargo.toml`, `Cargo.lock`,
`tasks/ops/dep-maintenance-bumps.md`, plus one test-only timing fix in
`src/server.rs` (pre-existing flake, unrelated to hyper; documented above).

Verification evidence:

- `cargo update --dry-run` → "Locking 0 packages to highest compatible
  versions" (staleness check clean; exactly-pinned graph current).
- `cargo test` → 291 unit + 47 integration passed, 0 failed (exit 0),
  matching the main baseline.
- `cargo clippy --all-targets` → clean, no warnings.
- `cargo build --release` → success (release profile, optimized).
- `cargo audit` → exit 0, no open advisories (295 scanned crates; chrono
  ignore in `.cargo/audit.toml` untouched).

Hyper pin landed at =1.13.1; WS-upgrade core task can now be built against
the final pin — no API changes needed at any call site (see Notes for the
behavioral surface analysis).
