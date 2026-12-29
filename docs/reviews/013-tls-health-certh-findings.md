---
status: resolved
last_updated: 2026-12-29
reviewed_code:
  - src/tls/config.rs
  - src/tls/acceptor.rs
  - src/tls/acme.rs
  - src/tls/redirect.rs
  - src/proxy/headers.rs
  - src/proxy/handler.rs
  - src/config/dynamic_config.rs
reviewer: opencode
based_on: External TLS scan (CertH, https://certh.csr.plus/domain/git.alk.dev), 2026-12
trigger: >-
  git.alk.dev scored A (98/100): "Certificate chain too long · HSTS not
  enabled · OCSP stapling not enabled". A+ additionally requires HSTS
  (≥180 days) and TLS 1.3 (we have TLS 1.3 already).
---

# Operational Review #013 — TLS Health (CertH Findings: HSTS, Chain Hygiene, OCSP)

## Purpose

An external TLS health scan of `git.alk.dev` returned A (98/100) with three
minor findings: certificate chain too long, HSTS not enabled, OCSP stapling
not enabled. This review maps each finding to the actual code, assesses
feasibility/severity for this deployment, and separates "fix" from
"documented non-fix".

Strengths confirmed by code reading (no action): a 7-suite ECDHE+AES-GCM-only
allowlist for TLS 1.2 (`src/tls/config.rs:14-22`), all standard TLS 1.3
suites, no CBC, no RSA key exchange, KX limited to X25519/P-256/P-384
(`config.rs:28`), 0-RTT disabled by omission, `acme-tls/1` ALPN co-residence
per RFC 8737, handshake timeout (review #010 C3). Cipher configuration is
already near Mozilla-"modern" quality.

---

## Critical Findings

### C1. HSTS not enabled — the only finding blocking A+ [new code, config-aware]

**Locations**: `src/proxy/headers.rs:21-41` (request-header injection only),
`src/proxy/handler.rs:130-137` (the one response-mutation point),
`src/proxy/mod.rs:19-42` (middleware stack on the proxy router)

HSTS is simply not implemented anywhere (`grep -ri hsts src/ deploy/` → no
matches). Design for the fix:

- **Config surface**: per-site fields in `SiteConfig` — which lives in
  *dynamic* config (`src/config/dynamic_config.rs`), so HSTS becomes
  hot-reloadable via SIGHUP/admin reload without restart, consistent with
  other per-site policy. Suggested fields: `hsts_max_age_secs` (0/absent =
  off), optional `hsts_include_subdomains`, `hsts_preload`.
- **Injection point**: response-layer middleware on the axum proxy router
  (`src/proxy/mod.rs`) rather than only the handler's response-split block —
  proxy-generated responses (404 unknown host, 429 rate-limit, 5xx via
  `ProxyError::into_response`) should also carry HSTS. Setting it in
  `handler.rs:130-137` only covers upstream responses.
- **Edge-proxy semantics**: strip any upstream `Strict-Transport-Security`
  header before injecting our own (consistent with the XFF "replace, not
  append" edge model, `headers.rs:28-32`).
- **Scope guards**: do NOT set HSTS on the plaintext HTTP→HTTPS redirect
  listener (`src/tls/redirect.rs:80-82,113-117`) — RFC 6797 ignores HSTS over
  plaintext. Health/admin endpoints are plaintext localhost HTTP
  (`src/main.rs:135-145`) — irrelevant.
- **Operator decision needed before enabling**: `includeSubDomains` affects
  sibling hostnames on the same domain (e.g. anything under `alk.dev`);
  HSTS is sticky client-side and a too-long max-age is hard to roll back.
  Recommended rollout: short max-age (e.g. 86400) → observe → raise to
  ≥15552000 (180 days) for A+.

Note: HSTS responses pass through the same response path as streaming bodies;
only `parts.headers` is touched, so this does not conflict with the
streaming-body fixes in review #009.

**Update (2026-12-29): fixed.** Per-site dynamic fields
(`hsts_max_age_secs`, `hsts_include_subdomains`, `hsts_preload`) + response
middleware (`src/proxy/hsts.rs`) layered as the outermost layer on the proxy
router (`proxy/hsts-middleware`, merged 05b6c90); proxy-generated 404/429/5xx
and upgrade refusals carry HSTS, upstream headers are replaced not appended,
redirect/plaintext listeners are exempt (proven by tests). Staged-rollout and
sticky-risk guidance documented in `config.md` (validation rule 27,
`HstsPreloadRequiresMaxAge`).

## Warning Findings

### W1. "Certificate chain too long" — manual-mode loader accepts any PEM bundle unvalidated [diagnose first, then S-sized fix]

**Location**: `src/tls/config.rs:33-44` (`load_certs`), `config.rs:78`
(`with_single_cert`), `src/tls/acme.rs:27-51` (ACME path)

Manual mode parses **every** PEM block in `cert_path` verbatim and passes all
of them to `with_single_cert` — no leaf-first ordering check, no root
trimming, no dedupe, no expiry check. If `git.alk.dev` is on manual mode, a
certbot-style `fullchain.pem` containing the root or a cross-signed
alternative chain would produce exactly this scan result. If it is on ACME
mode, the served chain is whatever Let's Encrypt returned
(`rustls-acme` resolver); a "too long" verdict there would be unusual and
should be re-verified.

**Action sequence**: (1) diagnose with
`openssl s_client -connect git.alk.dev:443 -servername git.alk.dev -showcerts`
before writing code; (2) add chain validation to `load_certs()` — leaf must
be first, reject (not auto-reorder) if ordering is wrong, warn if >3 certs,
drop nothing silently; (3) startup expiry check + warning log for manual
mode (review #006 §5.5 already notes expiry/chain validity are unchecked);
(4) manual-mode certs are loaded once at startup with no expiry monitoring —
expired manual cert currently requires restart with no warning until then.

**Update (2026-12-29): fixed.** Resolved-chain trimming implemented in
`src/tls/chain.rs` (+ minimal DER walker `src/tls/der.rs`): trailing
self-signed trust anchors are dropped with a WARN naming counts/rule, and a
`tls.max_served_chain_certs` cap (default 3, validated 1–16, rule 26)
truncates with a WARN — applied to the ACME resolver via the wrapping
`ChainTrimmingCertResolver` and to manual mode in `build_server_config`
(`tls/chain-hygiene`, merged df6ff88). Manual-mode hardening landed as
specified in (2)+(3): CA-first bundles rejected at startup, >3-cert bundles
WARN, leaf expiry WARN within 7 days / ERROR when expired. Verified against
an rcgen-built 4-cert diagnostic-shape fixture (addendum above); no silent
drops on either path.

### W2. OCSP stapling — rustls has protocol support but no fetcher; ~~recommend documented WONTFIX~~ decided WONTFIX [ADR-031]

**Locations**: `src/tls/config.rs:78` (uses `with_single_cert`, no OCSP
path), `src/tls/acceptor.rs:36-40` (ACME resolver)

Verified state of the ecosystem: rustls 0.23 *can* staple server-side
(`ServerConfig` builder offers an OCSP field / `CertifiedKey` can carry an
OCSP DER blob), but rustls ships **no OCSP fetcher/verifier/refresher** — you
must fetch the AIA URL and refresh the blob yourself (e.g. via the
`ocsp-stapler` crate wrapping the resolver), and rustls maintainers treat the
feature as effectively deprecated in favor of CRLs. For ACME mode,
rustls-acme 0.12 exposes no OCSP hooks at all.

**Recommendation**: WONTFIX with a documented rationale in
`docs/architecture/decisions/` (LE is deprecating OCSP support broadly;
many scanners flag it reflexively). Revisit only if a compliance requirement
mandates it. This is the operator's decision to confirm.

**Update (2026-12-29): decided WONTFIX.** The operator confirmed this
decision and recorded it in
[ADR-031](../architecture/decisions/031-ocsp-stapling.md): no stapling
pipeline is built or adopted; the scan deduction is accepted. Reopen
condition: a compliance requirement mandating OCSP. CRL-based revocation
checking is noted there as the alternative direction, also WONTFIX today.

### W3. ACME renewal has a silent-stop failure mode [verify + small fix, can ride with W1]

**Location**: `src/tls/acme.rs:153-158` (`state.next()` yielding `None` ends
the renewal loop), `acme.rs:117-123` (DirCache), `acme.rs:138-144`
(order errors are warn-and-retry)

Renewal is correctly wired (the `AcmeState` stream is polled continuously;
rustls-acme renews ~2/3 through validity — with a 73-day-remaining 90-day
cert the scan timing is consistent with normal operation). Two residual
risks: (a) if `state.next()` ever yields `None`, renewal silently stops — a
"log line is our only signal" situation that deserves an ERROR-level alert
and/or a cert-expiry metric; (b) persistent `EventError::Order` failure
leaves the old cert running until expiry with only per-order warnings.

**Cheap mitigation**: expose `days_to_expiry` (and last ACME event) on
`/admin/status` (`src/admin/handler.rs`), so external monitoring can alert.

**Update (2026-12-29): mitigated.** `/admin/status` now reports
`days_to_expiry`, `last_acme_event`, `last_acme_error` and `renewal_active`
(`src/tls/cert_health.rs` + `src/admin/handler.rs`,
`ops/admin-status-cert-expiry`, merged 3c17eb3). The renewal-stream silent
stop (W3a) is loud: `state.next() → None` emits an ERROR naming
"renewal has stopped" and flips a lasting `renewal_active=false` that
monitoring can alert on; persistent `order` errors are recorded as
`last_acme_error` (W3b). Residual risk accepted: an expired ACME cert still
runs to expiry after the stream stop — the loud state + ERROR close the "log
line is our only signal" gap, but alert routing is an operator concern.

### W4. No validation that per-site `host` is covered by the listener's `acme_domains` [small config-validation gap]

**Location**: `src/config/validation.rs:155` (ACME requires non-empty
domains), `validation.rs:227-272` (site checks)

An ACME listener can host a site whose `host` is not among its
`acme_domains`; that hostname gets no certificate → runtime handshake
failures only on that SNI. Add a validation rule: on an ACME listener, every
site `host` must appear in `acme_domains`. Manual mode is exempt (cert
serving is SNI-agnostic there today).

**Update (2026-12-29): fixed.** Validation rule 25
(`AcmeSiteHostUncovered`, exact case-insensitive hostname match, manual mode
exempt) runs on both startup and reload through the shared `validate()`;
a violating reload keeps the old config active
(`config/acme-domain-site-coverage`, merged b5ba49e).

## Suggestion Findings

### S1. Stateless TLS session tickets (optional hardening) [nice to have]

No `ticketer` is configured, so resumption is stateful-only via the default
256-entry `ServerSessionMemoryCache`. Fine for a single instance; a
`Ticketer` implementation would add stateless tickets with key rotation. Size
S-M. Defer unless handshake-load metrics say otherwise.

### S2. Redirect listener has no rate/body limiting [opportunistic]

**Location**: `src/tls/redirect.rs:80-82,113-117`

The plaintext redirect router bypasses the rate-limit/body-limit middleware
stack (wired only into the proxy router, `src/proxy/mod.rs:22-42`). Low
value 301s, but it is an unthrottled log-spam/DoS surface, and `Location`
echoes client Host (review #006 P2 open-redirect note). At minimum consider
applying the rate limiter here too.

### S3. Re-verify scan result after each TLS change [procedure]

CertH scores tracked externally; re-run the scan after W1 fix and after HSTS
lands to confirm movement from A → A+ and to record the chain fix.

---

## Addendum — 2026-12-29 production diagnostic (resolves W1's open question, no code change yet)

Ran the recommended diagnostic against production before decomposing this
work; raw capture + full analysis recorded in the **system repo**
(`dev1/tls-chain-diagnostic-2026-12-29.md` — production-specific detail
deliberately kept out of this public repo).

Outcome:

- **Mode confirmed: ACME** (Let's Encrypt production directory via
  rustls-acme) — the manual-mode bundle hypothesis W1 led with is **ruled
  out** for the current deployment.
- **Served chain is 4 certs**: leaf → LE intermediate → ISRG Root YE
  (cross-signed by ISRG Root X2) → ISRG Root X2 (cross-signed by ISRG Root
  X1). Handshake verifies fine (TLS 1.3, ECC chain).
- Diagnosis: rustls-acme's `DirCache` relays the **untrimmed compatibility
  chain as returned in the ACME order** — two of the four served certs are
  trust anchors that a conforming server should not serve. "Chain too long"
  is bundle content from the ACME path, not a manual-mode hygiene bug.

**Rescoped fix**: primary fix becomes **chain trimming / trust-anchor
dropping applied to the resolved (ACME or manual) cert before
`ResolvesServerCert`** — never silently dropped, WARN with counts; a
leaf-first ordering check and expiry warning for manual mode remain worth
adding as hardening (review #006 §5.5) but are not what prod needs today.

## Recommended Fix Sequence

1. ~~**Diagnose W1** from production first (`openssl s_client -showcerts`) —
   one command, determines whether the chain issue is manual-mode bundle
   hygiene or an ACME/scan artifact.~~ — **done** (addendum above, 2026-12-29).
2. ~~**Land C1 (HSTS)** — per-site dynamic-config fields + proxy-router
   response middleware + strip-upstream-HSTS + tests (including "no HSTS on
   the HTTP redirect listener" and "HSTS present on proxy-generated 404/429").
   Size M.~~ Coordinate — **done** (`proxy/hsts-middleware`, 2026-12-29).
   Coordinate with review #012 W3 (pemfile migration) if both touch
   `src/tls/` — pemfile migration landed first (53b1dd8/adrs in #012).
3. ~~**Land W1 fix + W3 status exposure + W4 validation** as one TLS-hygiene
   unit. Size S-M.~~ — **done** (`tls/chain-hygiene` df6ff88,
   `ops/admin-status-cert-expiry` 3c17eb3,
   `config/acme-domain-site-coverage` b5ba49e, 2026-12-29).
4. ~~**Document W2 (OCSP) as WONTFIX** in a short ADR~~ — **done**
   ([ADR-031](../architecture/decisions/031-ocsp-stapling.md), 2026-12-29).
5. Defer S1 (ticketer).

## References

- [Review #012](012-dependency-staleness-and-rustsec-audit.md) — rustls bump
  that should land before/with this work
- [Review #011](011-websocket-upgrade-not-supported-self-ban.md) — shares the
  accept-path/TLS area for its Option B splice
- [Review #006](006-attack-surface-review.md) §5.5, §1.2, §11 — unchecked
  cert validity, SNI non-validation, response-mutation surface
- CertH scan: https://certh.csr.plus/domain/git.alk.dev (A, 98/100)
- [ADR-031](../architecture/decisions/031-ocsp-stapling.md) — W2 decision
  (OCSP stapling WONTFIX)
- RFC 6797 (HSTS), RFC 8737 (TLS-ALPN-01), rustls/rustls#31 (OCSP status)
