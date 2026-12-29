---
status: resolved
last_updated: 2026-12-29
reviewed_code:
  - src/proxy/handler.rs
  - src/server.rs
  - src/config/static_config.rs
  - deploy/fail2ban/filter.d/reverse-proxy-badbots.conf
reviewer: code-reviewer
based_on: Production incident 2026-10-29 (fail2ban self-ban via /-/ws retry storm); dev1 system docs dev1/fail2ban.md, dev1/gitea.md
trigger: Gitea UI websocket endpoint degrades to 405/426 through the proxy; a middle-box retry storm on the operator's new ISP path trip-hacked the badbots fail2ban jail and banned the operator's own home network
---

# Operational Review #011 — Websocket Upgrade Not Supported (Gitea `/-/ws` Fallback, Polling, Self-Ban Incident)

## Purpose

On 2026-10-29 the operator's home network (`<operator home /24>`, new ISP after a
move) was banned by the `reverse-proxy-badbots` fail2ban jail on dev1. The
banning traffic was not hostile: it was the operator's own open Gitea tab
retrying Gitea's websocket endpoint, `/-/ws`, which the proxy cannot
upgrade. The incident exposed the gap this review documents: **the proxy has
no websocket (or any 101-upgrade) passthrough**, which (a) silently degrades
every Gitea session to HTTP polling and (b) generates a 405/426 noise floor
that user-side middle-boxes can amplify into fail2ban false positives.

Related deploy-side work already completed outside this repo on 2026-10-29:

- dev1's live `reverse-proxy-badbots` jail got a negative lookahead
  `(?!path=/-/ws\b)` on the connect-line so Gitea websocket retries can never
  trip it again (verified with `fail2ban-regex` in both directions:
  `CONNECT /-/ws status=405` → 0 matches; `CONNECT /proxy.php status=404` → 1
  match — real scanner CONNECTs still ban).
- `<operator home /24>` added to jail `ignoreip` (stale old-ISP
  `<previous home /24>` removed; backup of the pre-fix filter at
  `/tmp/badbots.conf.bak-20261029` on dev1).

The deploy-side incident write-up lives in the system repo at
`/workspace/system/dev1/fail2ban.md` ("Known trap: logged-in browsers trip
badbots via /-/ws"); the filter fix itself is synced to
`deploy/fail2ban/filter.d/reverse-proxy-badbots.conf` in this commit.

Findings are grouped as in prior reviews:
- **Critical** — the functional gap itself
- **Warning** — operational interactions that produce incidents
- **Suggestion** — tests, config, observability for the fix

---

## Evidence (production access log, 2026-10-29)

Gitea's UI, after a failed websocket handshake, degrades to a polling loop:
`GET /user/stopwatches` + `GET /notifications/new` every ~10s (all 200 OK —
the UI works, only live notification push is lost).

The websocket attempts themselves:

```
2026-10-29T03:47:44Z ... client_ip=<operator home IP> method=CONNECT path=/-/ws status=405 upstream=127.0.0.1:3000 duration_ms=2
2026-10-29T03:48:18Z ... client_ip=<operator home IP> method=CONNECT path=/-/ws status=405 upstream=127.0.0.1:3000 duration_ms=1
GET /-/ws → status=426 (Upgrade Required)
```

Historical rate on the operator's previous ISP: 22 `CONNECT /-/ws` 405s
spread over six+ weeks (below fail2ban's maxretry) — the UI effectively polls
and retries the websocket only occasionally. Under the new ISP's network
path, retries fired every few seconds, crossing the badbots jail maxretry
within minutes.

---

## Critical Findings

### C1. Upgrade requests are forwarded through a pooled hyper-util client that cannot complete a 101 handshake [new code required]

**Location**: `src/proxy/handler.rs:25-26` (client fields),
`src/proxy/handler.rs:206-250` (`build_upstream_request` header copy),
`src/proxy/handler.rs:107-112` (upstream send via pooled client)

The forward path builds an upstream request with `Request::builder()...`
copies **all** client headers (`Connection`, `Upgrade` included — they are
hop-by-hop) and sends it through the pooled `hyper_util::client::legacy`
clients (`Client<HttpConnector, Body>` / rustls-wrapped). This path:

1. Does not guarantee `Connection: Upgrade`/`Upgrade: websocket` survive
   hyper's hop-by-hop handling to the upstream — and even when they do, a
   **101 Switching Protocols response cannot be spliced back** through the
   pooled-connection plumbing: the caller has no `OnUpgrade` handle and no
   bidirectional copy between the client-side (axum/hyper server, served via
   `serve_connection_with_upgrades`, `src/server.rs:494`) and the
   upstream-side response.
2. So upstream Gitea receives a plain request for `/-/ws` with no upgrade →
   answers **426 Upgrade Required** (GET path) and the browser never gets a
   live socket. For `CONNECT`, upstream's router answers **405**.

Observed end state: every session falls back to the ~10s polling loop
described above. Gitea itself fully supports the endpoint; the proxy is the
bottleneck.

**Recommended fix** — one of:

- **Option A (hyper plumbing)**: for requests bearing an `Upgrade` header,
  bypass the pooled client: open a dedicated upstream stream
  (`HttpConnector` per connection or hyper's low-level send with
  `OnUpgrade` on the response, `hyper::upgrade::on()` server-side),
  complete the 101 handshake, then `tokio::io::copy_bidirectional()` between
  the client-side upgraded stream and the upstream stream. Requires passing
  the upgraded *server-side* stream into the handler — `axum`/`hyper`
  `on()` at the server layer, not just the response body.
- **Option B (TCP-level splice, simpler + robust)**: on the TLS-terminated
  accept path, peek the request head before handing the connection to
  hyper; if it is an upgrade request, forward the (rewritten-host) head to a
  fresh upstream TCP connection, forward the upstream's response head, then
  `tokio::io::copy_bidirectional` raw streams for the lifetime of the
  connection. Bypasses all hyper/axum upgrade machinery entirely; the
  handshake and every subsequent frame are preserved byte-for-byte.
  Interacts with C2 below (h2 vs h1 detection) since peeking is only
  meaningful on h1.

Both options must preserve:

- the rewritten `Host` header (existing logic, `build_upstream_request`)
- read/write byte limits are **not** the same as the body-`limit_bytes`
  config — the splice must not be subject to the 100 MiB request-body cap
- graceful shutdown: upgraded streams should be excluded from (or drained
  on) `InFlightCounter` shutdown with a bounded grace period; long-lived
  websockets make "wait for all in-flight connections" hang the drain
  without a cap

**Severity rationale**: feature is fully broken today (polling fallback for
every user), and the 405/426 noise it generates is the fuel for
self-ban-class incidents (see W1). It is not currently an outage vector, but
the combination with user-side middle-boxes makes it user-impacting in the
field.

**Update (2026-12-29): fixed (operator Option A).** The dedicated h1 upgrade
path lives in `src/proxy/upgrade_h1.rs::negotiate_h1_upgrade` (per-upgrade
`TcpStream`/TLS connect, hyper `conn::http1::handshake` +
`conn.with_upgrades()`) and is claimed in `claim_h1_upgrade`
(`src/proxy/handler.rs`). Upgrade intent is detected pre-`remove_hop_by_hop`
(`src/proxy/upgrade.rs::detect_upgrade_intent`); the request is rebuilt
through the pooled-client header pipeline (`remove_hop_by_hop`,
`inject_proxy_headers`) and `reinject_upgrade_headers` deliberately
re-injects `Connection: Upgrade` + the original `Upgrade` token into the
dedicated upstream request. All C1 preservation constraints verified in the
final state: Host rewrite applies to the upgrade path (same
`build_upstream_request`; asserted on the upstream wire head in tests),
spliced bytes never flow through the axum body-limit layer (no
`limit_bytes` interaction), connect/request timeouts bracket only the
handshake (post-101 splice is exempt), and teardown is bounded (h1 splice is
excluded from the generic drain + fixed 5s grace `UPGRADED_DRAIN_GRACE_SECS`;
see the W2 update). Merge `744e653`.

---

### C2. HTTP/2 websocket (RFC 8441 / extended CONNECT) is half-wired [new code required]

**Location**: `src/server.rs:464,491` (`enable_connect_protocol()` on both
builders)

Both builders enable `connect_protocol`, which is necessary for
HTTP/2 extended CONNECT (`:protocol: websocket`) — but no handler path
supports completing it (same gap as C1, plus the h2 variant). Browsers that
negotiate HTTP/2 with ALPN (the common case for this TLS-terminating proxy)
use the extended-CONNECT form for `wss://`; they do not fall back to h1 for
websocket attempts on an h2 connection. Result: for upgraded sessions the
browser can never complete the handshake regardless of C1's h1 outcome,
until either:

- the h2 path implements extended-CONNECT upgrade splicing, or
- the proxy forces websocket-bound requests onto h1 (not generally possible
  once ALPN negotiated h2 for the client connection), or
- `/-/ws` requests get answered with a fast, clean h2 `RST`-style refusal so
  the client application layer gives up retrying quickly (mitigation only).

Note the interplay with review #007 C1 (now implemented
`connection_idle_timeout_secs` / keep-alive): extended-CONNECT streams are
long-lived; h2 keep-alive settings must not reap them. Fold this into the
fix (see W2).

**Update (2026-12-29): fixed — RFC 8441 implemented, no fallback.** The h2
extended-CONNECT path is a first-class deliverable per the operator's
2026-12-29 Option A decision: `claim_h2_upgrade` (`src/proxy/handler.rs`)
claims `CONNECT` requests carrying `:protocol: websocket` (only), translates
the handshake to an RFC 6455 h1 upstream negotiation, answers with the RFC
8441 bare `200`, and splices through the exact same
`copy_bidirectional`/`SpliceTracker` machinery as h1 (merge `0cda41e`;
verified mechanics write-up in `tasks/proxy/h2-extended-connect-websockets.md`
Notes; e2e echo test over a real h2-ALPN connection). Non-websocket
`:protocol` values keep fast 501.

---

## Warning Findings

### W1. fail2ban badbots jail treats the proxy's own 405s as bot traffic — self-ban path [deploy existing, synced 2026-10-29]

**Location**: `deploy/fail2ban/filter.d/reverse-proxy-badbots.conf:3`

The connect-line failregex counted **any** `CONNECT`/`PROPFIND` regardless of
path. Gitea clients send `CONNECT /-/ws` (retry) which the proxy answers 405
via upstream; a client-side middle-box that retries aggressively (observed
on the operator's new ISP) crosses maxretry and gets the *logged-in
legitimate user* banned by their own browser tab.

**Fix (shipped 2026-10-29)**: negative lookahead
`method=(PROPFIND|CONNECT) (?!path=/-/ws\b)[^ ]* status=\d+` — synced from
the dev1 live file into this repo (this commit). Keep the two in sync in
future deployment procedure; treat any new "garbage method" pattern with the
same care (add path-based exclusions for endpoints real clients legitimately
touch).

**Update (2026-12-29): dispositioned (already shipped, retention guarded).**
The lookahead in `deploy/fail2ban/filter.d/reverse-proxy-badbots.conf` is now
guarded in-repo by the test `fail2ban_badbots_connect_failregex_keeps_ws_
path_lookahead` (fix-sequence step 6: kept in place after WS support); it
must survive in dev1 deployments through the rollout (see the migration
checklist in `tasks/review/websocket-upgrade.md`).

### W2. Upgraded connections vs idle/keep-alive timeouts and FD budget [verify during fix]

**Locations**: `src/config/static_config.rs` (`connection_idle_timeout_secs`,
`max_connections`), `src/server.rs` (builders), `src/config/fd_budget.rs`

Once C1/C2 land, every long-lived websocket is a permanently-open
connection. Two constraints:

- keep-alive / idle timeouts introduced by review #007 C1 must be verified to
  not reap upgraded streams (h1: after 101, hyper is out of the loop — fine
  via Option B or plain upgrade splicing; h2: extended-CONNECT streams are
  hyper-managed — confirm keep_alive_interval/timeout semantics)
- `max_connections` + `fd_budget` budget each WS as a full connection slot;
  a browser with many tabs (or an open wiki page per LLM worker — this box
  serves per-LLM accounts that poll constantly) can pin slots indefinitely.
  Bump the default budget accounting or track upgraded connections under a
  separate cap.

**Update (2026-12-29): verified in the final state; FD-budget part
dispositioned with rationale.** Timeouts: after a 101 hyper is out of the
loop on h1 (splice is a bare `copy_bidirectional`) and a
`SpliceGuard` holds `IdleState::in_flight > 0`, which provably suppresses the
idle watchdog (e2e test with 200ms idle timeout exchanging frames across two
idle windows both for h1 and h2; unit test
`splice_tracker_keeps_idle_watchdog_blocked`). On h2, hyper's PING
keep-alive is connection-wide and frame-activity based and cannot reap an
established quiet extended-CONNECT stream (documented from hyper 1.13.1
sources in the h2 task Notes; watchdog no-reap asserted). FD budget:
implemented as accounting, not a cap — every splice still holds its
`max_connections` semaphore slot for its whole lifetime and additionally
consumes one dedicated upstream FD (per-splice cost 2), so the all-upgraded
worst case remains bounded by the existing `max_connections` + FD-budget
check; the rationale and the decision **not** to add a separate
`max_upgraded_connections` cap are documented in
`docs/architecture/operations.md#upgraded-websocket-connection-accounting`
(merge `eeb9e0a`/`7380a38`, h2 half `0f1bee8`/`0cda41e`).

### W3. Gitea UI polling loop is per-tab and chatty enough to matter [ops note]

`GET /user/stopwatches`/`/notifications/new` every ~10s per open tab, all the
way through the stack (proxy → gitea → Postgres). With per-LLM accounts
(operators + agents) driving sessions in parallel, the polling loop is
non-trivial background load. This is the same order of magnitude as the
bot-render burn documented in the crawler blocklist work (2026-10-25,
dev1/firewall.md) and is the strongest argument for C1: websockets replace
the polling loop entirely.

**Update (2026-12-29): closed by C1/C2 in code.** With `enable_websockets`
enabled for the site, the upgrade path replaces the polling loop with a live
socket (both h1 and h2 client connections; the upgrade path was verified
through the full stack, real TLS listener included). Production confirmation
(polling-loop disappearance) is a rollout-verification step — see the
checklist in `tasks/review/websocket-upgrade.md`.

---

## Suggestion Findings

### S1. Integration tests for upgrade passthrough [new code required, with C1]

Cover at minimum:
1. h1 `Connection: Upgrade` → upstream 101 → bidirectional echo through the
   proxy (use a tiny local WS echo server; `websocat` or `tokio-tungstenite`
   in tests)
2. mid-stream teardown (client or upstream drops) releases FDs (guards the
   review #007 C1 family of regressions)
3. upgrade request to a dead upstream → 502, client socket closes cleanly
4. h2 client negotiating websockets: either full RFC 8441 support verified
   with a h2 client, or a fast clean refusal (never a hang)
5. fail2ban filter file test: `CONNECT /-/ws ` never matches; scanner
   CONNECTs still match (mirror the dev1 fail2ban-regex checks)

**Update (2026-12-29): all five delivered** in `tests/integration_test.rs`
(`ws_upgrade_tests` module, merges `eeb9e0a`/`fc1e77c`) + lib e2e tests in
`src/server.rs`:

1. `h1_upgrade_echoes_websocket_frames_bidirectionally_through_tls_listener`
   (tokio-tungstenite echo upstream, real TLS listener, text + binary frames)
2. `ws_client_teardown_mid_stream_releases_permit_and_in_flight_slot` +
   `ws_upstream_teardown_mid_stream_releases_permit_and_terminates_client`
   (both directions, permit + in-flight accounting asserted via
   `await_idle`)
3. `ws_upgrade_to_dead_upstream_answers_502_closes_client_and_releases_resources`
4. exceeded the spec: full RFC 8441 implemented, not a refusal —
   `h2_extended_connect_websocket_completes_rfc8441_handshake_and_echoes`
   (WS-over-h2 via tokio-tungstenite on both ends) plus
   `h2_extended_connect_websocket_to_dead_upstream_resolves_fast_with_502`
   and `h2_extended_connect_non_websocket_protocol_refused_fast_with_501`
5. **deviation (recorded)**: delivered as
   `fail2ban_badbots_connect_failregex_keeps_ws_path_lookahead` — an
   in-repo file-content guard on the failregex (lookahead present, `client_ip`
   anchor, `method=(PROPFIND|CONNECT)` anchor) rather than a running
   `fail2ban-regex` mirror. Behavioral verification against log lines remains
   the 2026-10-29 dev1 `fail2ban-regex` checks documented in the deploy-side
   write-up; the in-repo guard prevents silent regression of the filter file
   itself.

### S2. Config toggle + log handling for upgrade traffic [config, with C1]

Add `enable_websockets` (default true once C1 lands) so operators can fall
back to current behavior if a regression ships. While WS is unsupported,
`CONNECT` requests currently log at INFO with tiny durations — fine — but
retry storms of hundreds of lines/min suggest a WARN with coalescing once
WS support exists, since a working WS makes `CONNECT` noise vanish instead.

**Update (2026-12-29): shipped, with two recorded deviations.**
- `enable_websockets` is a **per-site** (`SiteConfig`), hot-reloadable field
  rather than a global flag (websocket passthrough is a per-backend
  property; follows the ADR-015 per-site timeout pattern, validated on
  reload via the existing config pipeline). **Default remains `false`**
  where the review said "default true once C1 lands": the deliberate
  rollout posture is behavior-identical until the operator flips it per
  site during the production verification checklist — the flip is a config
  change applied via the admin reload API, no restart. Documented in
  `docs/architecture/config.md` (`sites[].enable_websockets`, default
  table, TOML example).
- Refusal log handling: upgrade-shaped non-claimable requests log the usual
  REQUEST line **plus** a coalesced WARN (`prefix = "UPGRADE_REFUSED"`), one
  per host+path per 60s window (`RefusalWarnCoalescer`, memory-bounded at
  4096 entries with window-based eviction), instead of a per-request WARN.

### S3. Observability: count upgraded vs polling sessions [nice to have]

Expose `upgraded_connections` alongside `in_flight_connections`
([review #007 S1](007-connection-lifecycle-and-deployment-drift.md) family)
so the polling-loop share of sessions is visible and the C1 payoff can be
measured after rollout.

**Update (2026-12-29): shipped.** `upgraded_connections` is on
`/admin/status` (`src/admin/handler.rs::StatusResponse`, fed from the splice
`InFlightCounter`); `in_flight_connections` semantics unchanged.

---

## Recommended Fix Sequence

1. Land C1 (Option B splice preferred for robustness + minimal plumbing), with S1
2. Verify W2 (timeouts, FD budget accounting with long-lived connections)
3. Decide C2: implement RFC 8441 or ship fast-refusal + document browsers-on-h2 behavior
4. Ship image + config (`enable_websockets = true`) — deployment procedure follows the standard one (review #007's migration list applies: admin key, logrotate postrotate/USR1, config fields)
5. Verify in production: `wss://git.alk.dev/-/ws` completes via browser; Gitea UI stops the 10s polling loop; no `/-/ws` 405s in `/var/log/reverse-proxy/access.log`; fail2ban jails stable over 24h
6. Keep the 2026-10-29 badbots lookahead in place after WS support (defense in depth against middle-box weirdness)

**Closeout (2026-12-29)**: steps 1–4 and 6 are complete in code (step 1
landed as Option A per the operator's decomposition decision, not Option B;
step 3 resolved as "implement RFC 8441"); step 5 is the production
verification half of the rollout checklist appended to the checkpoint task
`tasks/review/websocket-upgrade.md`. Source-level work for this review is
done; only production deployment/verification remains.

## References

- [Review #007](007-connection-lifecycle-and-deployment-drift.md) — idle/concurrency caps this interacts with (C1/C2 there)
- [Review #009](009-fix-never-deployed-and-streaming-body-bug.md) — streaming-body bug family; the 100 MiB body cap must not apply to spliced upgrade streams
- dev1 docs — `/workspace/system/dev1/fail2ban.md` (2026-10-29 incident note + filter backup path), `dev1/gitea.md`
- RFC 7230 §6.1 (Connection/Upgrade hop-by-hop), RFC 8441 (Bootstrapping WebSockets with HTTP/2)

---

## Addendum — 2026-12-27 verification pass (no code change yet)

HEAD was re-audited against the current tree ahead of decomposing this work.
All citations above remain accurate except one line-drift: C1's
`build_upstream_request` now sits at `src/proxy/handler.rs:218-256`, with the
header-copy loop at handler.rs:247-249 and Host rewrite at handler.rs:251-253
(lines 206-216 now hold `build_upstream_uri`).

**Material correction to C1's premise**: the review says the forward path
copies "all client headers (`Connection`, `Upgrade` included)". In reality
`remove_hop_by_hop` runs first (`src/proxy/handler.rs:60`,
`src/proxy/headers.rs:4-13`) and strips `connection`, `upgrade`,
`keep-alive`, `transfer-encoding`, `te`, `trailers`, `proxy-auth*` — so
upgrade headers are deliberately stripped, not merely lost to hyper hop-by-hop
handling. End behavior is unchanged (upstream sees no Upgrade; Gitea answers
426/405), but any fix must not assume `Connection`/`Upgrade` survive into
`req.headers()` at the axum/handler layer. This strengthens the case for
**Option B**: the raw wire bytes on the accept path (pre-hyper, pre-router)
still contain the intact upgrade head, and that is where the splice should
read them.

Additional facts gathered for the future fix (verified this pass): the
connection semaphore permit is acquired per-TCP-connection in the accept loop
and held for the connection task's lifetime (`src/server.rs:404-415`), and
`drain_in_flight` is already timeout-bounded (`src/server.rs:527-541`) — so
long-lived upgraded streams would exhaust the shutdown grace period rather
than hang it (W2's concern is bounded, but every restart would hit the
timeout path unless upgraded streams get their own drain policy). Body-limit
(`src/proxy/body_limit.rs`) is wired only into the axum router
(`src/proxy/mod.rs:26-34`), so a pre-router splice bypasses the 100 MiB cap
naturally, satisfying the C1 constraint with no special-casing.

---

## Decomposition addendum — 2026-12-29 (operator decision: Option A)

Ahead of task decomposition the operator has **selected Option A (hyper
plumbing) over Option B (TCP-splice)**. Rationale: Option B's peek-and-splice
runs on the raw accept stream and is inherently **h1-only** — it cannot serve
RFC 8441 extended-CONNECT websockets over an h2 client connection, and h2
client-side support is a firm requirement going forward. Consequences:

- C2 is no longer a post-hoc "decide" item; **h2 extended-CONNECT support is
  in scope as a first-class deliverable** (with a fast, clean refusal as a
  documented interim fallback only if the underlying crates cannot support
  it).
- The addendum's material correction above remains central: with Option A the
  fix must read upgrade intent **before** `remove_hop_by_hop` strips
  `Connection`/`Upgrade`, and must deliberately re-inject those headers into
  the dedicated upstream request.
- All C1 preservation constraints carry over unchanged (Host rewrite, no
  body-limit interaction, bounded drain, W2 accounting).

Recommended decomposition (see `tasks/proxy/`): config toggle/refusal
skeleton (S) → h1 upgrade core, Option A (L) → upgraded-connection
accounting/drain (M) → test scaffolding + WS echo fixture (M, parallelizable)
→ h2 extended-CONNECT (M).