---
status: draft
last_updated: 2026-12-29
---

# Configuration

## What It Is

The configuration system defines how the proxy is configured, how configuration
is loaded, and how dynamic configuration can be reloaded without restarting the
process.

## Why It Exists

The proxy needs to be configurable without hard-coding domains, upstream
addresses, or TLS settings. The configuration system separates immutable
startup parameters (bind addresses, TLS mode) from runtime-adjustable
parameters (site definitions, rate limits) using the `ArcSwap` pattern proven
in the alknet project.

## Architecture

```
config.toml
    │
    ▼
┌──────────────────────┐
│  serde::Deserialize   │
│  (TOML → Config)     │
└──────────┬───────────┘
           │
           ▼
┌──────────────────────┐
│  StaticConfig         │
│  (immutable)         │
│                      │
│  health_check_port   │
│  admin_key_path      │
│  log_level           │
│  log_format          │
│                      │
│  listeners[]         │
│  ┌────────────────┐  │
│  │ Listener 1      │  │
│  │ bind_addr       │  │
│  │ http_port       │  │
│  │ https_port      │  │
│  │ tls.mode        │  │
│  │ tls.acme_domains│  │
│  │ tls.acme_cache_dir│ │
│  │ tls.acme_directory│ │
│  │ tls.cert_path   │  │
│  │ tls.key_path    │  │
│  └────────────────┘  │
│  ┌────────────────┐  │
│  │ Listener N      │  │
│  │ ...             │  │
│  └────────────────┘  │
└──────────────────────┘

┌──────────────────────┐
│  DynamicConfig        │
│  (hot-reloadable)     │
│                       │
│  sites[]              │
│  rate_limit           │
│  body_limit           │
│                       │
│  ← ArcSwap →          │
│  ConfigReloadHandle    │
│  .reload(new_config)  │
└───────────────────────┘
```

## Static vs Dynamic Configuration

This split follows the pattern established in alknet (alknet ADR-030, not
this project) and adapted for our simpler use case. See ADR-019 for the
rationale behind the `[[listeners]]` configuration format.

### StaticConfig

Immutable after startup. Changes require a process restart.

| Field | Type | Description |
|-------|------|-------------|
| `listeners` | `Vec<ListenerConfig>` | Independent TLS endpoints, each with its own bind address and TLS config (see ADR-019) |
| `allow_wildcard_bind` | `bool` | Allow `0.0.0.0` as a bind address. Required for container deployments. Default: `false` (see ADR-016, ADR-020) |
| `health_check_port` | `u16` | Port for local health check endpoint (default: `9900`; set to `0` to disable; bound to `127.0.0.1` only; see ADR-013, ADR-022) |
| `admin_key_path` | `String` | Path to file containing the admin Bearer token (default: `/etc/reverse-proxy/admin-key`; empty string to disable admin endpoints; see ADR-028) |
| `shutdown_timeout_secs` | `u64` | Maximum seconds to wait for in-flight requests during graceful shutdown (default: `30`; the grace covers ordinary in-flight HTTP requests/connections only — upgraded (websocket/spliced) connections are drained on a separate fixed 5s force-close grace so long-lived websockets cannot exhaust the window on every restart; see the [shutdown sequence](operations.md#shutdown-sequence) and the [upgraded-connection accounting rationale](operations.md#upgraded-websocket-connection-accounting), review #011 W2/S3) |
| `connection_idle_timeout_secs` | `u64` | Server-side idle timeout for client TLS connections. Idle HTTP/2 connections are closed after this duration (with keep-alive pings at 15s intervals to detect dead peers). HTTP/1.1 connections are closed if the client doesn't send a complete request header within this duration. Prevents FD exhaustion from abandoned connections (default: `60`; must be > 0; see review #007 C1) |
| `tls_handshake_timeout_secs` | `u64` | Maximum seconds a client may take to complete the TLS handshake. Stalled handshakes (e.g. crawlers/slowloris clients that open a TCP connection but never send a ClientHello) are closed after this duration, releasing the FD and connection slot. Without it, a stalled handshake holds an FD + connection semaphore permit indefinitely (default: `10`; must be > 0; see review #010 C3) |
| `max_connections` | `usize` | Maximum number of concurrent client TLS connections **process-wide**. The connection semaphore is shared across all HTTPS listeners, so this is a global cap — not a per-listener cap. When the limit is reached, new connections wait in the OS TCP backlog until a slot frees (default: `1024`; must be > 0; see review #007 C2, review #010 C4). Upgraded (websocket/spliced) connections hold a slot for the splice lifetime and are accounted as 2 FDs each (client + dedicated upstream socket); see the [upgraded-connection accounting rationale](operations.md#upgraded-websocket-connection-accounting) — there is intentionally no separate `max_upgraded_connections` cap |
| `logging` | `LoggingConfig` | Logging configuration (see below) |

**LoggingConfig** (nested in `[logging]` TOML section):

| Field | Type | Description |
|-------|------|-------------|
| `level` | `"trace"`, `"debug"`, `"info"`, `"warn"`, `"error"` | Logging verbosity |
| `format` | `"text"` or `"json"` | Log output format |
| `log_file_path` | `String` | Path to log file. When set, structured logs are written to this file in addition to stdout/stderr. Strongly recommended for fail2ban integration in container deployments (see ADR-020). Default: not set (file logging disabled) |

**Note**: All log output uses `with_ansi(false)` to disable ANSI escape codes.
This is critical for fail2ban regex matching and Docker log output (see ADR-024).
Both text and JSON formats produce plain-text output without color codes.

**Note**: The entire `LoggingConfig` (including `log_file_path`) is static and
requires a process restart to change. However, the log file can be reopened
without restarting by sending `SIGUSR1` to the process — this closes the
current file handle and opens a new one at the same path. This enables
standard `postrotate` logrotate configs (rename + signal) without the
`copytruncate` workaround that creates sparse files. See review #007 W1.

**ListenerConfig** (per-listener static config):

| Field | Type | Description |
|-------|------|-------------|
| `bind_addr` | `String` | IP address to bind to (must be explicit, no `0.0.0.0`; see ADR-016) |
| `http_port` | `u16` | Port for HTTP→HTTPS redirect (default: `80`; set to `0` to disable; valid values: 0 or 1–65535). Note: the implementation currently uses `u32`; this must be changed to `u16` to match the architecture spec (see Security Review W12). |
| `https_port` | `u16` | Port for TLS listener (default: `443`) |
| `tls.mode` | `"acme"` or `"manual"` | Certificate provisioning mode |
| `tls.acme_domains` | `Vec<String>` | Domains for ACME SAN certificate (ACME mode only) |
| `tls.acme_cache_dir` | `String` | ACME state cache directory |
| `tls.acme_directory` | `"production"` or `"staging"` | Let's Encrypt directory |
| `tls.acme_contact` | `String` | Contact email for ACME registration (e.g., `"mailto:admin@example.com"`). Required for production; Let's Encrypt rejects registrations without a contact email. Must contain a non-empty email after `mailto:` with an `@` sign. See OQ-10, OQ-13. |
| `tls.cert_path` | `String` | Certificate file path (manual mode only) |
| `tls.key_path` | `String` | Private key file path (manual mode only) |
| `tls.max_served_chain_certs` | `usize` | Maximum number of certificates served to TLS clients (leaf + intermediates). Applies to both ACME and manual modes as chain post-processing before the cert resolver. Certificates are never dropped silently: trailing self-signed trust-anchor certs are dropped with a WARN naming how many were dropped and by which rule, and any further truncation to the cap logs a WARN with counts. Default: `3`; must be 1–16 (see validation rule 26). |

**Note on `X-Forwarded-Proto`**: The `X-Forwarded-Proto` header is derived
from which listener port received the request: `https` for requests on the
listener's `https_port`, `http` for requests on the `http_port`. In practice,
since the HTTP listener sends a 301 redirect rather than proxying,
`X-Forwarded-Proto` is always `"https"` for proxied requests. See proxy.md and
OQ-11.

**Why listeners are static:** Each listener requires binding a TCP socket and
constructing a TLS acceptor — operations that fundamentally require a restart.
Changing a listener's bind address, TLS mode, or certificate configuration
cannot be done without creating new listeners. See ADR-008 and ADR-019.

### DynamicConfig

Hot-reloadable at runtime via `ArcSwap`. Changes take effect for new
connections immediately.

| Field | Type | Description |
|-------|------|-------------|
| `sites` | `Vec<SiteConfig>` | Site definitions (hostname → upstream mapping) |
| `rate_limit.requests_per_second` | `u32` | Rate limit per IP (global in Phase 1) |
| `rate_limit.burst` | `u32` | Burst capacity (global in Phase 1) |
| `body_limit_bytes` | `u64` | Max request body size in bytes (global in Phase 1) |

**SiteConfig:**

| Field | Type | Description |
|-------|------|-------------|
| `host` | `String` | Hostname to match (e.g., `"git.alk.dev"`) |
| `upstream` | `String` | Upstream address. Supports Docker DNS (`gitea:3000`), loopback (`127.0.0.1:3000`), LAN IPs, and tunnel endpoints. No assumption about upstream locality (see ADR-020) |
| `upstream_scheme` | `"http"` or `"https"` | Protocol for upstream connection (default: `"http"`) |
| `upstream_connect_timeout_secs` | `u64` | TCP connect timeout in seconds (default: `5`; see ADR-015, ADR-017) |
| `upstream_request_timeout_secs` | `u64` | Full request timeout in seconds (default: `60`; see ADR-015, ADR-017) |
| `enable_websockets` | `bool` | Websocket / 101-upgrade handling for this site (default: `false`; see note below) |
| `hsts_max_age_secs` | `u64` | HSTS `max-age` in seconds for this site (default: `0` = HSTS disabled; see HSTS note below) |
| `hsts_include_subdomains` | `bool` | Append `includeSubDomains` to the site's HSTS header (default: `false`; see HSTS note below) |
| `hsts_preload` | `bool` | Append `preload` to the site's HSTS header (default: `false`; see HSTS note below) |

**Note on `enable_websockets`**: This field is per-site (in `SiteConfig`,
hot-reloadable) rather than a global static flag because websocket passthrough
is a per-backend property — Gitea needs it, static sites do not — and
following the per-site pattern of the timeout fields (ADR-015). With `false`
(default), upgrade-shaped requests are handled exactly as before (hop-by-hop
`Connection`/`Upgrade` headers are stripped and the request is forwarded, so
the upstream answers 405/426). With `true`, an h1 upgrade request
(`Connection: Upgrade` + `Upgrade` header) is served through the dedicated
h1 upgrade path: a fresh upstream connection (bypassing the pooled client)
carries the re-injected `Connection: Upgrade`/`Upgrade` headers upstream; an
upstream `101` response is relayed verbatim (minus the `server` header) and
the connection is spliced bidirectionally — spliced bytes are exempt from the
body limit, `upstream_request_timeout_secs`, and the idle watchdog, and are
released together with their connection-semaphore permit when either end
drops. An h2 extended CONNECT carrying `:protocol: websocket` (RFC 8441 — the
form browsers use for `wss://` on an h2 connection) is served through the
same claim path: it is translated to an RFC 6455 h1 handshake upstream,
answered with a bare `200` (the RFC 8441 success response), and spliced with
the identical machinery. A non-101 upstream answer (426, 405, …) is forwarded
as an ordinary proxied response. Still-refused shapes: plain h1 `CONNECT` →
`405` and h2 extended CONNECT with a `:protocol` other than `websocket` →
`501` (built by `refuse_upgrade()`, plus a coalesced WARN
`UPGRADE_REFUSED`, one per host+path per minute, alongside the usual
per-request REQUEST log line); those headers are attached without an `Allow`
header (the proxy forwards arbitrary methods).

**Note on HSTS (`hsts_max_age_secs`, `hsts_include_subdomains`, `hsts_preload`)**:
These per-site fields (in `SiteConfig`, hot-reloadable) control the
`Strict-Transport-Security` response header injected by the proxy-router
response middleware (`src/proxy/hsts.rs`). The fields live in dynamic config,
so HSTS can be enabled, tuned (e.g. raised from a rollout max-age to the final
value), or disabled without restarting; `ConfigReloadHandle::reload` validates
and swaps the whole `DynamicConfig` atomically.

- **Injection point**: the middleware runs on the axum proxy router, so
  HSTS is set on every response for the matched host, not just upstream 200s —
  proxy-generated 404 (unknown host under an `includeSubDomains` parent),
  429 (rate limit), 5xx (`ProxyError::into_response`), and websocket-upgrade
  refusals also carry the header. Only response headers are touched (no body
  buffering), so streaming responses are unaffected.
- **Edge-proxy semantics**: any `Strict-Transport-Security` header received
  from an upstream is removed before our value is injected — replace, never
  append, mirroring the X-Forwarded-For edge model. When a site has
  `hsts_max_age_secs = 0` (or absent), no HSTS header is emitted at all and
  upstream HSTS headers are stripped.
- **Unknown-host matching**: for a `Host` that is not in the routing table,
  the policy of the most specific configured site with
  `hsts_include_subdomains = true` whose host is a parent domain of the
  request host applies (RFC 6797 `includeSubDomains` semantics). Unrelated
  unknown hosts get no HSTS header.
- **Format**: a single header, `max-age=<N>`, plus `; includeSubDomains` and
  `; preload` when the corresponding flags are set. Preload-list eligibility
  additionally requires `includeSubDomains` (required by the HSTS preload
  list rules) — this pairing is documented but not enforced by validation;
  only "`hsts_preload` without a positive `hsts_max_age_secs`" is a
  validation error. Negative `max-age` cannot occur: the field is `u64` and a
  negative TOML value is rejected at parse time.
- **Scope guards**: HSTS is never sent over plaintext. It is only wired into
  the HTTPS proxy router — the HTTP→HTTPS redirect listener
  (`src/tls/redirect.rs`) and the plaintext localhost health/admin listener
  (`src/health.rs`) never emit the header.
- **Sticky-risk warning (`hsts_include_subdomains`)**: flipping
  `includeSubDomains` on affects every sibling hostname under the same parent
  domain that browsers will then refuse to serve over HTTP, and HSTS state is
  sticky client-side for the full max-age — once enabled with a long max-age,
  rolling it back for real users is slow (they keep the policy until the old
  max-age elapses or they clear HSTS state). Confirm the domain scope before
  enabling; treat this as an operator-confirmed default (`false`).
- **Staged rollout (recommended)**: set a short max-age first, e.g.
  `hsts_max_age_secs = 86400` (1 day), observe traffic and error rates for at
  least that long, and only then raise it — the CertH A+ threshold requires a
  `max-age` of ≥ `15552000` (180 days). Browsers honor the larger max-age on
  every subsequent response, so raising is instant; but a too-long max-age
  applied too early is sticky (see above). Disable (`0`/absent) only if
  something breaks, then restart the rollout from a short value.

Sites are defined per listener in the `[[listeners]]` entries for organizational
purposes, but at runtime they are collected into a single global routing table
in `DynamicConfig`. The proxy looks up the `Host` header in this global table to
route requests. Hostnames must be unique across all listeners — a `Host` header
can only match one site definition, regardless of which listener received the
request. See ADR-019 for the rationale behind the `[[listeners]]` configuration
format.

**Why these are dynamic:** See ADR-008 for the rationale. Site definitions
and rate limits are per-request concerns that should not require restarting
the proxy or dropping active connections. Rate limits and body limits are
global settings in Phase 1; per-site configuration for these is deferred to
Phase 2.

### Default Values

| Field | Type | Default | Required |
|-------|------|---------|----------|
| `allow_wildcard_bind` | `bool` | `false` | No |
| `health_check_port` | `u16` | `9900` | No |
| `admin_key_path` | `String` | `/etc/reverse-proxy/admin-key` | No |
| `shutdown_timeout_secs` | `u64` | `30` | No |
| `connection_idle_timeout_secs` | `u64` | `60` | No |
| `tls_handshake_timeout_secs` | `u64` | `10` | No |
| `max_connections` | `usize` | `1024` | No |
| `logging.level` | `String` | `"info"` | No |
| `logging.format` | `String` | `"text"` | No |
| `logging.log_file_path` | `String` | (not set) | No |
| `listeners[].http_port` | `u16` | `80` | No |
| `listeners[].https_port` | `u16` | `443` | No |
| `listeners[].tls.acme_directory` | `String` | `"production"` | No |
| `listeners[].tls.acme_contact` | `String` | — | Yes (ACME mode only) |
| `listeners[].tls.max_served_chain_certs` | `usize` | `3` | No |
| `sites[].upstream_scheme` | `String` | `"http"` | No |
| `sites[].upstream_connect_timeout_secs` | `u64` | `5` | No |
| `sites[].upstream_request_timeout_secs` | `u64` | `60` | No |
| `sites[].enable_websockets` | `bool` | `false` | No |
| `sites[].hsts_max_age_secs` | `u64` | `0` (disabled) | No |
| `sites[].hsts_include_subdomains` | `bool` | `false` | No |
| `sites[].hsts_preload` | `bool` | `false` | No |
| `rate_limit.requests_per_second` | `u32` | — | Yes |
| `rate_limit.burst` | `u32` | — | Yes |
| `body.limit_bytes` | `u64` | — | Yes |

Fields without defaults are required and must be specified in the config file.

## Config Reload

### ArcSwap Pattern

`DynamicConfig` is wrapped in `Arc<ArcSwap<DynamicConfig>>`. This provides:

- **Lock-free reads**: Every handler reads the current config via a single
  `Arc` dereference — no lock contention on the request hot path.
- **Atomic writes**: `ConfigReloadHandle::reload(new_config)` swaps the entire
  config atomically. All new requests see the new config immediately.
- **No partial updates**: The entire config is swapped at once. There's no risk
  of reading a half-updated config.

See [ADR-008](decisions/008-static-dynamic-config-split.md) for the rationale
behind this split.

### Reload Trigger

Config reload is triggered by two mechanisms:

1. **SIGHUP**: Re-reads the config file, validates, and swaps DynamicConfig if
   valid. Simple and well-understood, but provides no feedback on success or
   failure.

2. **Admin HTTP endpoint**: The `POST /admin/reload` endpoint on the health
   check listener (`127.0.0.1:9900`) performs the same action as SIGHUP but
   returns a structured response indicating success or failure. Requires a
   Bearer token from the admin key file. See ADR-028 for details.

Both mechanisms converge on the same code path:
1. Re-read the config file from disk
2. Deserialize into `DynamicConfig`
3. Validate (check upstream reachability is optional)
4. Call `ConfigReloadHandle::reload(new_config)`

### Static Config Changes During Reload

When the config file is reloaded (via SIGHUP or admin HTTP endpoint), the entire file
is read and validated — both static and dynamic portions. This provides early
error detection for misconfigurations that would prevent a restart from
succeeding.

If the full config fails validation, the reload is rejected and the old
DynamicConfig remains active.

If the full config passes validation but static fields have changed, the
DynamicConfig is swapped normally and a warning is logged listing the changed
static fields and noting that a restart is required for those changes to take
effect. This gives operators early feedback about config drift.

Only the DynamicConfig portion is swapped via ArcSwap. StaticConfig changes
require a process restart to take effect.

**Important**: The `ConfigReloadHandle` must track the last-known StaticConfig
so that it can correctly detect changes on subsequent reloads. After each
successful reload, the stored StaticConfig is updated with the new value (via
`ArcSwap<StaticConfig>` or similar interior mutability). This prevents stale
warnings: if the same static config change is present on two consecutive
reloads, the operator should see the warning only once, not on every reload.

### Reload Serialization

Reload operations are serialized using a `tokio::sync::Mutex` on the reload
code path. If a reload is in progress (triggered by SIGHUP or admin HTTP) and
a second reload is requested, the second request waits for the first to
complete, then re-reads the config file (getting the latest version) and
proceeds. This prevents race conditions where two concurrent reloads could apply
an older config over a newer one.

### Config File TOCTOU Protection

Both SIGHUP and admin HTTP reload paths compare the config file's modification
timestamp before and after reading. If the file changed during the read, the
reload is rejected with a "please retry" message. This detects the common case
of a config management tool mid-write. See ADR-029.

Operators should use atomic file replacement for config rotation: write to a
temporary file in the same directory, then `rename()` over the target. This
is the standard safe pattern and is what tools like Ansible do with their
`copy` module's `validate` parameter.

### Reload Validation Consistency

The `cli_allow_wildcard_bind` flag is stored in `ConfigReloadHandle` at startup
and used for reload validation, ensuring that a config accepted at startup
will also be accepted on reload. If the proxy was started with
`--allow-wildcard-bind`, reload will also allow `0.0.0.0` bind addresses. See
ADR-030.

### Out of Scope: File Watching

Automatic file watching (inotify, fsnotify, etc.) is out of scope for Phase 1.
Config reload is triggered explicitly by SIGHUP or admin HTTP endpoint. File
watching adds complexity (debouncing, handling atomic renames, handling editor
swap files) that is not justified for a single-instance proxy with infrequent
config changes.

## TOML Config Format

### Multi-Config (Dedicated-IP Per Domain)

The primary deployment model — each listener on its own IP with its own TLS
certificate:

```toml
# reverse-proxy config

# Global settings
health_check_port = 9900     # Local health check (0 to disable)
admin_key_path = "/etc/reverse-proxy/admin-key"  # Empty string to disable
# connection_idle_timeout_secs = 60  # Server-side idle timeout (default: 60)
# tls_handshake_timeout_secs = 10     # TLS handshake timeout (default: 10)
# max_connections = 1024              # Max concurrent TLS connections, process-wide across all listeners (default: 1024)

[logging]
level = "info"
format = "text"                  # "text" or "json"
# log_file_path = "/var/log/reverse-proxy/access.log"  # Optional; always-on when set

[rate_limit]
requests_per_second = 10
burst = 20

[body]
limit_bytes = 104857600          # 100 MB

# Listener 1: git.alk.dev on its own IP
[[listeners]]
bind_addr = "203.0.113.10"
http_port = 80
https_port = 443

[listeners.tls]
mode = "acme"
acme_domains = ["git.alk.dev"]
acme_cache_dir = "/var/lib/reverse-proxy/acme-cache-git"
acme_directory = "production"
acme_contact = "mailto:admin@alk.dev"

[[listeners.sites]]
host = "git.alk.dev"
upstream = "127.0.0.1:3000"
upstream_scheme = "http"
# upstream_connect_timeout_secs = 5    # Default: 5s
# upstream_request_timeout_secs = 60    # Default: 60s
# enable_websockets = false             # Websocket upgrade handling (default: false)
# hsts_max_age_secs = 0                 # HSTS max-age (default: 0 = disabled; staged rollout: 86400 → ≥15552000 for A+)
# hsts_include_subdomains = false       # includeSubDomains (sticky — hard to roll back, see HSTS note)
# hsts_preload = false                  # preload (requires includeSubDomains per preload-list rules)

# Listener 2: alk.dev on its own IP with a manual certificate
[[listeners]]
bind_addr = "203.0.113.11"
http_port = 80
https_port = 443

[listeners.tls]
mode = "manual"
cert_path = "/etc/ssl/alk.dev/fullchain.pem"
key_path = "/etc/ssl/alk.dev/privkey.pem"

[[listeners.sites]]
host = "alk.dev"
upstream = "127.0.0.1:8080"
upstream_scheme = "http"
```

### Shared-IP Multi-Domain (SAN Certificate)

A single listener serving multiple domains with one SAN certificate:

```toml
# Global settings
health_check_port = 9900
admin_key_path = "/etc/reverse-proxy/admin-key"

[logging]
level = "info"
format = "text"
# log_file_path = "/var/log/reverse-proxy/access.log"  # Optional; always-on when set

[rate_limit]
requests_per_second = 10
burst = 20

[body]
limit_bytes = 104857600

# Single listener with multi-domain SAN certificate
[[listeners]]
bind_addr = "203.0.113.10"
http_port = 80
https_port = 443

[listeners.tls]
mode = "acme"
acme_domains = ["git.alk.dev", "alk.dev"]
acme_cache_dir = "/var/lib/reverse-proxy/acme-cache"
acme_directory = "production"
acme_contact = "mailto:admin@alk.dev"

[[listeners.sites]]
host = "git.alk.dev"
upstream = "127.0.0.1:3000"

[[listeners.sites]]
host = "alk.dev"
upstream = "127.0.0.1:8080"
```

### Validation

On startup, the config is validated:

1. At least one `[[listeners]]` entry must exist
2. Each listener's `bind_addr` is not `0.0.0.0` unless `allow_wildcard_bind` is enabled. This can be enabled via config (`allow_wildcard_bind = true`) or CLI flag (`--allow-wildcard-bind`). Either source enables it — it is an OR relationship, not AND. The CLI flag does not override the config value; if either is set, wildcard binding is allowed.
3. Each listener's `bind_addr` and `https_port` combination must be unique
4. In ACME mode, `acme_domains` must be non-empty
5. In manual mode, `cert_path` and `key_path` must both be set and the files
   must be readable
6. Each site must have a `host` and `upstream`
7. Site `host` values must be unique across all listeners (no duplicate
   hostnames, even across different listeners). Duplicate hostnames would create
   ambiguous routing — the proxy would not know which listener's upstream to
   route a request to when the `Host` header matches multiple sites.
8. `rate_limit.requests_per_second` must be > 0
9. `body.limit_bytes` must be > 0
10. Each listener's `bind_addr` and `http_port` combination must be unique
    (prevents bind-time errors, same as rule 3 for `https_port`)
11. Within a listener, `http_port` and `https_port` must differ
12. `https_port` must be 1–65535 (required — TLS needs a port)
13. `http_port` must be 0 (disabled) or 1–65535
14. `health_check_port` must not conflict with any listener's `http_port` or
    `https_port` on the same bind address
15. Site `host` values must not include a port number (e.g., `git.alk.dev`,
    not `git.alk.dev:443`)
16. Site `host` values must be valid hostnames (not IP addresses, not
    including ports). Hostnames are normalized to lowercase during validation.
17. `upstream` must be in `host:port` format where `port` is a required integer
    1–65535 and the host part must be a valid DNS hostname or IP address.
    IPv6 addresses must use bracket notation (e.g., `[::1]:3000`). Values
    like `!!!bad!!!:3000` or `@#$%:8080` are rejected. The host part is
    validated as follows: bracket-enclosed values are parsed as IPv6
    addresses; otherwise the host part must parse as a valid `IpAddr` or
    pass `is_valid_hostname` validation (same rules as site `host` values).
    Examples: `gitea:3000`, `127.0.0.1:3000`, `[::1]:3000`. Invalid examples:
    `gitea` (missing port), `http://gitea:3000` (includes scheme), `10.0.0.5`
    (missing port), `!!!bad!!!:3000` (invalid host part). The
    `upstream_scheme` field handles the protocol.
18. `upstream_scheme` values are case-sensitive: only `"http"` or `"https"`
    (lowercase). Default is `"http"`.
19. In ACME mode, `tls.acme_contact` must be a valid `mailto:` URI with a
    non-empty email address containing an `@` sign
    (e.g., `"mailto:admin@example.com"`). Values like `"mailto:"` (empty
    email) or `"mailto:user"` (no `@`) are rejected. Let's Encrypt requires
    a contact email for production certificate requests.
20. `admin_key_path` must be either an empty string (disabled) or an absolute
     path. Relative paths and paths containing `..` are rejected. This prevents
     path traversal attacks on the admin key file.
21. `connection_idle_timeout_secs` must be > 0. A zero value would disable
     the server-side idle timeout, reintroducing the FD exhaustion bug from
     review #007 C1.
22. `max_connections` must be > 0. A zero value would deadlock the connection
     semaphore, preventing any client connection from being accepted. The
     semaphore is shared across all listeners (review #010 C4), so
     `max_connections` is the process-wide cap rather than per-listener.
23. `tls_handshake_timeout_secs` must be > 0. A zero value would immediately
     kill every TLS handshake, preventing any client connection from
     completing (review #010 C3).
24. `max_connections` + 64 reserved FDs must fit under the process's soft
    `RLIMIT_NOFILE` (checked at startup and on reload, Unix only; skipped
    when the limit is `RLIM_INFINITY`). This is an environment-dependent
    check, separate from the pure TOML rules above. With the connection
    semaphore shared across listeners (review #010 C4), connection FDs are
    capped at exactly `max_connections` process-wide; the reserved headroom
    covers listener sockets, the log file, ACME renewal sockets, epoll/timer
    FDs, and stdin/stdout/stderr. A soft limit at or below the Docker default
    (1024) also triggers a prominent startup warning even when the budget
    fits (review #010 C2).
25. In ACME mode, every site `host` on the listener must appear in that
    listener's `acme_domains` list (exact hostname match, case-insensitive;
    wildcards such as `*.example.com` are not supported in `acme_domains`).
    A site whose host is not in the list would receive no certificate and fail
    TLS handshakes on that SNI — the failure is now caught at config time with
    an error naming the offending host and listener (review #013 W4). Manual
    mode is exempt (cert serving is SNI-agnostic there today).
26. `tls.max_served_chain_certs` must be > 0 and <= 16. The served chain always
    includes at least the leaf (a value of 0 would serve no certificate), and
    values above 16 would serve an absurdly long chain. The default (3) matches
    the leaf + intermediates shape of a real CA chain; trust anchors are already
    dropped before the cap applies, so raising it should rarely be necessary
    (review #013 W1 / task `tls/chain-hygiene`).
27. `hsts_max_age_secs` must be ≥ 0 (enforced by the `u64` type — negative
    values are rejected by TOML deserialization). `hsts_preload = true`
    requires `hsts_max_age_secs > 0` (review #013 C1). Enabling `preload`
    also requires `includeSubDomains` per the HSTS preload-list rules —
    documented pairing, not enforced by validation (see the HSTS note in the
    `SiteConfig` section above). HSTS is hot-reloadable: the fields live in
    dynamic config and apply on reload without a restart (staged rollout
    guidance in the `SiteConfig` section).

On SIGHUP reload, the same validation applies. If the new config fails
validation, the reload is rejected and the old config remains active. An error
is logged.

**On startup**: If config validation fails, the process exits with a non-zero
code and logs the validation errors. The proxy will not start with an invalid
configuration.

## Design Decisions

All design decisions are documented as ADRs in [decisions/](decisions/).

| ADR | Decision | Summary |
|-----|----------|---------|
| [003](decisions/003-toml-config.md) | TOML configuration format | Rust-native, unambiguous, excellent serde support |
| [008](decisions/008-static-dynamic-config-split.md) | Static/dynamic config split | Immutable StaticConfig, hot-reloadable DynamicConfig via ArcSwap |
| [010](decisions/010-multi-site-phase1.md) | Multi-site in Phase 1 | Multiple domains from initial release |
| [011](decisions/011-multi-domain-tls.md) | Multi-domain TLS config | Single SAN certificate covering all domains |
| [013](decisions/013-health-check-port.md) | Health check on separate local port | Localhost-only HTTP health check, configurable port |
| [014](decisions/014-unix-socket-reload.md) | ~~Unix domain socket config reload API~~ | ~~Programmatic reload with success/failure feedback~~ (Superseded by ADR-028) |
| [015](decisions/015-per-site-timeouts.md) | Per-site upstream timeouts with defaults | 5s connect / 60s request defaults, per-site overrides |
| [016](decisions/016-explicit-bind-address.md) | Explicit bind address required | Rejects `0.0.0.0` to prevent accidental exposure |
| [019](decisions/019-multi-config-listeners.md) | Multi-config listeners | `[[listeners]]` supporting both dedicated-IP and shared-IP deployment models |
| [020](decisions/020-container-deployment.md) | Container deployment model | Flexible upstream addressing; `allow_wildcard_bind` override for containers |
| [026](decisions/026-connector-timeout-ceiling.md) | Connector timeout ceiling | 30s ceiling on connector, per-site timeout via tokio::time::timeout |
| [027](decisions/027-admin-socket-resource-limits.md) | ~~Admin socket resource limits~~ | ~~5s read timeout, 4096 byte line length limit~~ (Deprecated by ADR-028) |
| [028](decisions/028-admin-http-api.md) | Authenticated HTTP admin API | Bearer token auth on health check port; replaces Unix domain socket |
| [029](decisions/029-config-reload-toctou.md) | Config file TOCTOU mitigation | mtime check before and after config read; reject reload if file changed |
| [030](decisions/030-wildcard-flag-consistency.md) | Store cli_allow_wildcard_bind in ConfigReloadHandle | Consistent validation between startup and reload |

## Open Questions

Open questions are tracked in [open-questions.md](open-questions.md). Key
questions affecting this document:

- ~~**OQ-04**: Should config reload support a Unix domain socket API in addition
  to SIGHUP?~~ (resolved — ADR-014, now superseded by ADR-028: authenticated
  HTTP admin API)
- ~~**OQ-07**: Should per-site TLS overrides be supported for mixed ACME/manual
  domains?~~ (resolved — ADR-019: `[[listeners]]` with per-listener TLS config)
- **OQ-13**: Should `acme_contact` support multiple email addresses? (see
  [open-questions.md](open-questions.md))
- **OQ-14**: Should rate limiter eviction interval and max age be configurable?
  (see [open-questions.md](open-questions.md))