---
status: open
last_updated: 2026-12-27
reviewed_code:
  - Cargo.toml
  - Cargo.lock
reviewer: opencode
based_on: Periodic dependency staleness check requested by operator (no triggering incident)
trigger: >-
  All dependencies are exactly-pinned ("=x.y.z") and last comprehensively
  bumped ~2 months ago; as part of the 2026-12 review pass the operator asked
  for a staleness check and a RustSec/security audit before any other work
---

# Operational Review #012 — Dependency Staleness and RustSec Audit

## Purpose

Cargo.toml pins every dependency to an exact version (`=`), which means
updates never happen implicitly — only via deliberate edits. As of
2026-12-27 (verified against the live crates.io API and OSV.dev/RustSec for
every pinned version), several pins carry known advisories, including four in
`rustls` itself — the crate doing our TLS termination at the edge.

Findings are grouped as in prior reviews. Severity here reflects exposure of
*this* deployment (edge TLS proxy, untrusted clients), not generic advisory
severity alone.

---

## Summary of advisories affecting current pins

| Advisory | Crate (pinned) | Fixed in | Severity | Impact on us |
|---|---|---|---|---|
| RUSTSEC-2026-0285 | rustls 0.23.28 | 0.23.45 | MODERATE | TLS 1.3 handshake messages accepted across encryption-level boundaries |
| RUSTSEC-2026-0346 | rustls 0.23.28 | 0.23.46 | MODERATE | `Debug` impls of session values expose master secrets / resumption PSKs (relevant: we log with tracing) |
| RUSTSEC-2026-0348 | rustls 0.23.28 | 0.23.46 | LOW | Brotli cert-compression (RFC 8879) allocates up to 1 GiB pre-authentication — DoS surface on an internet-facing TLS endpoint |
| RUSTSEC-2026-0349 | rustls 0.23.28 | 0.23.46 | LOW | Unauthenticated ServerHello poisons per-name KX record → later connections downgraded to classical KX |
| RUSTSEC-2026-0386 | tokio 1.45.1 | 1.51.6 / 1.53.3 | — | `AsyncFd::new` and related constructors violate I/O safety |
| RUSTSEC-2026-0650 | serde_json 1.0.140 | 1.0.157 | — | Parsing `Value` from untrusted input can overflow the stack |
| RUSTSEC-2026-0649 | serde_json 1.0.140 | 1.0.157 | — | Deserializing `RawValue` from a map skips JSON validation |
| RUSTSEC-2026-0659 | serde_json 1.0.140 | 1.0.156 | — | Deserializing `bool` as a map key → non-UTF-8 error message |
| RUSTSEC-2025-0055 | tracing-subscriber 0.3.19 | 0.3.20 | LOW | ANSI escape-sequence injection into logs via user input (our log format has ANSI disabled globally, but the fix should land anyway) |
| RUSTSEC-2026-0190 | anyhow 1.0.102 | 1.0.103 | — | Unsoundness in `Error::downcast_mut()` |

## Critical Findings

### C1. rustls 0.23.28 carries four advisories and is the edge TLS terminator [update patch-level]

**Location**: `Cargo.toml` (`rustls = "=0.23.28"`, also tokio-rustls / hyper-rustls / rustls-acme stack all ride on it)

Four issues, two MODERATE (handshake state machine, secret-logging via
`Debug`), two LOW (pre-auth Brotli decompression DoS; ServerHello KX-record
poisoning enabling downgrade of later handshakes). All fixed by moving to
0.23.46+; latest in the line is **0.23.49** (0.24 exists only as pre-release).
This is a patch-level bump within the pin; no API changes expected.

### C2. tokio 1.45.1 AsyncFd I/O safety advisory [update]

`AsyncFd::new` and related constructors violate I/O safety (fixed in 1.51.6;
also patched in 1.53.3). We use tokio's full feature set including AsyncFd in
the accept/timeout plumbing. 1.x minor bumps within tokio are generally
drop-in; the advisory is fixed by 1.53.3, latest stable is 1.55.0.

## Warning Findings

### W1. serde_json 1.0.140 stack-overflow on untrusted input

Three advisories fixed in 1.0.156/1.0.157. We parse config TOML (trusted) but
also emit/admin-interpret JSON (`serde_json` in admin handlers); treat bump
as low-cost hygiene.

### W2. tracing-subscriber 0.3.19 / anyhow 1.0.102 minor advisories

ANSI-escape log poisoning (fixed 0.3.20; we run `with_ansi(false)`, impact
currently nil) and `anyhow::Error::downcast_mut` unsoundness (fixed 1.0.103).
Pure patch bumps.

### W3. rustls-pemfile is unmaintained (RUSTSEC-2025-0134) [migrate]

No fixed version exists; upstream recommends `rustls-pki-types` APIs, which
we already depend on (pinned 1.12.0). Usage is confined to manual-cert loading
in `src/tls/config.rs` (`load_certs`, parsing `cert_path`/`key_path` PEMs) —
a small, self-contained migration. Fold into the TLS-hygiene work in
[review #013](013-tls-health-certh-findings.md) or land with the C1 bump.

## Suggestion Findings

### S1. Notable non-advisory staleness [update, tiered]

- Already current: **axum 0.8.9 is the latest stable** (the assumed-stale
  assumption does not hold for it); `hex`, `toml 0.8.23`, `signal-hook 0.3`
  are current within their lines.
- Safe same-line updates (patch/minor within pinned line): hyper 1.6.0 →
  1.13.1, hyper-util 0.1.17 → 0.1.22, http-body(-util), hyper-rustls 0.27.11,
  tokio-rustls 0.26.6, rustls-native-certs 0.8.5, rustls-pki-types 1.16.0,
  tower 0.5.3, tracing 0.1.45, thiserror 2.0.24, arc-swap 1.9.5, clap 4.6.10,
  futures 0.3.34, serde 1.0.230, tokio-stream 0.1.19 (dev), reqwest 0.12.28
  (dev), subtle/sha2/rand/hex/libc/sd-notify caret pins.
- Breaking-if-attempted (0.x minor = breaking; defer, no advisory pressure):
  rustls-acme 0.12.1 → 0.13–0.16, reqwest 0.12 → 0.13, rcgen 0.13 → 0.14
  (dev), rand 0.9 → 0.10, sha2 0.10 → 0.11, signal-hook 0.3 → 0.4, toml 0.8 →
  1.x, sd-notify 0.4 → 0.5.

### S2. Add a periodic `cargo audit` step to the routine

Because everything is exactly-pinned, staleness is invisible. A recurring
check (`cargo audit` + `cargo outdated`, run at each review pass) prevents
this gap from recurring; document the command in AGENTS.md.

## Recommended Fix Sequence

1. Land one maintenance commit: rustls → 0.23.49, tokio → 1.53.3+ (or 1.55.0),
   serde_json → 1.0.157, tracing-subscriber → 0.3.24, anyhow → 1.0.105, plus
   the W3 rustls-pemfile → rustls-pki-types migration. Size S.
2. Same line-up commit or a second one: the S1 same-line updates
   (hyper, hyper-util, tower, et al). Run `cargo test` + `cargo clippy`.
3. Defer 0.x-minor jumps (S1 breaking tier) to a dedicated maintenance window;
   rustls-acme 0.13+ only if/when a needed feature appears in its changelog.

## References

- [Review #013](013-tls-health-certh-findings.md) — TLS work that will touch
  the same `src/tls/config.rs` area (coordinate the pemfile migration there)
- RUSTSEC advisory database (https://rustsec.org), OSV.dev
