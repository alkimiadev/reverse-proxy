use std::collections::HashSet;
use std::path::Path;

use thiserror::Error;

use super::dynamic_config::DynamicConfig;
use super::static_config::StaticConfig;
use crate::tls::chain::MAX_SERVED_CHAIN_CERTS_UPPER_BOUND;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ValidationError {
    #[error("at least one listener must be defined")]
    NoListeners,
    #[error("listener {bind_addr}: bind_addr is 0.0.0.0 but allow_wildcard_bind is not enabled (config or CLI flag required)")]
    WildcardBindNotAllowed { bind_addr: String },
    #[error("duplicate bind_addr:https_port combination: {bind_addr}:{https_port}")]
    DuplicateHttpsBind { bind_addr: String, https_port: u16 },
    #[error("listener {bind_addr}: ACME mode requires acme_domains to be non-empty")]
    AcmeDomainsEmpty { bind_addr: String },
    #[error("listener {bind_addr}: manual mode requires both cert_path and key_path")]
    ManualCertMissing { bind_addr: String },
    #[error("listener {bind_addr}: cert_path '{path}' is not readable: {reason}")]
    CertPathNotReadable {
        bind_addr: String,
        path: String,
        reason: String,
    },
    #[error("listener {bind_addr}: key_path '{path}' is not readable: {reason}")]
    KeyPathNotReadable {
        bind_addr: String,
        path: String,
        reason: String,
    },
    #[error("site '{host}': host must be set")]
    SiteHostEmpty { host: String },
    #[error("site '{host}': upstream must be set")]
    SiteUpstreamEmpty { host: String },
    #[error("duplicate site host '{host}' across listeners")]
    DuplicateSiteHost { host: String },
    #[error("rate_limit.requests_per_second must be > 0, got {value}")]
    RequestsPerSecondZero { value: u32 },
    #[error("body.limit_bytes must be > 0, got {value}")]
    BodyLimitBytesZero { value: u64 },
    #[error("duplicate bind_addr:http_port combination: {bind_addr}:{http_port}")]
    DuplicateHttpBind { bind_addr: String, http_port: u16 },
    #[error(
        "listener {bind_addr}: http_port ({http_port}) and https_port ({https_port}) must differ"
    )]
    HttpsAndHttpPortSame {
        bind_addr: String,
        http_port: u16,
        https_port: u16,
    },
    #[error("listener {bind_addr}: https_port must be 1-65535, got {https_port}")]
    HttpsPortInvalid { bind_addr: String, https_port: u16 },
    #[error("listener {bind_addr}: http_port must be 0 (disabled) or 1-65535, got {http_port}")]
    HttpPortInvalid { bind_addr: String, http_port: u16 },
    #[error("health_check_port {health_check_port} conflicts with listener {bind_addr}:{port}")]
    HealthCheckPortConflict {
        health_check_port: u16,
        bind_addr: String,
        port: u16,
    },
    #[error("site '{host}': host must not include a port number")]
    SiteHostContainsPort { host: String },
    #[error("site '{host}': invalid hostname (must be a valid DNS name, not an IP address)")]
    SiteHostInvalid { host: String },
    #[error(
        "site '{host}': upstream must be in host:port format with port 1-65535, got '{upstream}'"
    )]
    UpstreamInvalid { host: String, upstream: String },
    #[error("site '{host}': upstream_scheme must be 'http' or 'https', got '{scheme}'")]
    UpstreamSchemeInvalid { host: String, scheme: String },
    #[error("listener {bind_addr}: ACME mode requires acme_contact to be a valid mailto: URI (e.g., \"mailto:admin@example.com\")")]
    AcmeContactInvalid { bind_addr: String },
    #[error("listener {bind_addr}: site '{host}' is not covered by acme_domains (ACME mode requires every site host to be listed in the listener's acme_domains)")]
    AcmeSiteHostUncovered { bind_addr: String, host: String },
    #[error("admin_key_path must be an absolute path or empty, got '{path}'")]
    AdminKeyPathNotAbsolute { path: String },
    #[error("admin_key_path must not contain '..' path traversal: '{path}'")]
    AdminKeyPathTraversal { path: String },
    #[error("connection_idle_timeout_secs must be > 0, got {value}")]
    ConnectionIdleTimeoutZero { value: u64 },
    #[error("tls_handshake_timeout_secs must be > 0, got {value}")]
    TlsHandshakeTimeoutZero { value: u64 },
    #[error("max_connections must be > 0, got {value}")]
    MaxConnectionsZero { value: usize },
    #[error("listener {bind_addr}: max_served_chain_certs must be > 0, got {value}")]
    MaxServedChainCertsZero { bind_addr: String, value: usize },
    #[error(
        "listener {bind_addr}: max_served_chain_certs must be <= {upper_bound}, got {value}"
    )]
    MaxServedChainCertsTooLarge {
        bind_addr: String,
        value: usize,
        upper_bound: usize,
    },
    #[error(
        "max_connections ({max_connections}) + reserved FDs ({reserved}) exceeds soft RLIMIT_NOFILE ({soft_limit}); \
         raise nofile (docker-compose ulimits / systemd LimitNOFILE, e.g. 8192) or lower max_connections"
    )]
    MaxConnectionsExceedsNofile {
        max_connections: usize,
        soft_limit: u64,
        reserved: u64,
    },
    #[error("site '{host}': hsts_preload requires hsts_max_age_secs > 0")]
    HstsPreloadRequiresMaxAge { host: String },
}

pub fn validate(
    static_config: &StaticConfig,
    dynamic_config: &DynamicConfig,
    cli_allow_wildcard_bind: bool,
) -> Result<(), Vec<ValidationError>> {
    let mut errors = Vec::new();

    let allow_wildcard = static_config.allow_wildcard_bind || cli_allow_wildcard_bind;

    if static_config.listeners.is_empty() {
        errors.push(ValidationError::NoListeners);
    }

    let mut https_bind_keys = HashSet::new();
    let mut http_bind_keys = HashSet::new();

    for listener in &static_config.listeners {
        if listener.bind_addr == "0.0.0.0" && !allow_wildcard {
            errors.push(ValidationError::WildcardBindNotAllowed {
                bind_addr: listener.bind_addr.clone(),
            });
        }

        let https_key = (listener.bind_addr.as_str(), listener.https_port);
        if !https_bind_keys.insert(https_key) {
            errors.push(ValidationError::DuplicateHttpsBind {
                bind_addr: listener.bind_addr.clone(),
                https_port: listener.https_port,
            });
        }

        if listener.http_port > 0 {
            let http_key = (listener.bind_addr.as_str(), listener.http_port);
            if !http_bind_keys.insert(http_key) {
                errors.push(ValidationError::DuplicateHttpBind {
                    bind_addr: listener.bind_addr.clone(),
                    http_port: listener.http_port,
                });
            }
        }

        if listener.https_port == 0 {
            errors.push(ValidationError::HttpsPortInvalid {
                bind_addr: listener.bind_addr.clone(),
                https_port: listener.https_port,
            });
        }

        if listener.http_port > 0 && listener.http_port == listener.https_port {
            errors.push(ValidationError::HttpsAndHttpPortSame {
                bind_addr: listener.bind_addr.clone(),
                http_port: listener.http_port,
                https_port: listener.https_port,
            });
        }

        if listener.tls.max_served_chain_certs == 0 {
            errors.push(ValidationError::MaxServedChainCertsZero {
                bind_addr: listener.bind_addr.clone(),
                value: listener.tls.max_served_chain_certs,
            });
        } else if listener.tls.max_served_chain_certs > MAX_SERVED_CHAIN_CERTS_UPPER_BOUND {
            errors.push(ValidationError::MaxServedChainCertsTooLarge {
                bind_addr: listener.bind_addr.clone(),
                value: listener.tls.max_served_chain_certs,
                upper_bound: MAX_SERVED_CHAIN_CERTS_UPPER_BOUND,
            });
        }

        match listener.tls.mode.as_str() {
            "acme" => {
                if listener.tls.acme_domains.is_empty() {
                    errors.push(ValidationError::AcmeDomainsEmpty {
                        bind_addr: listener.bind_addr.clone(),
                    });
                } else {
                    // acme_domains entries are exact hostnames in the current
                    // config format; wildcards (e.g. "*.example.com") are not
                    // supported. If wildcard support is ever added, this rule
                    // must be updated to match sites against wildcard entries.
                    // Comparison is case-insensitive because DNS names are.
                    for site in &listener.sites {
                        let covered = listener
                            .tls
                            .acme_domains
                            .iter()
                            .any(|d| d.eq_ignore_ascii_case(&site.host));
                        if !covered {
                            errors.push(ValidationError::AcmeSiteHostUncovered {
                                bind_addr: listener.bind_addr.clone(),
                                host: site.host.clone(),
                            });
                        }
                    }
                }
                let contact = &listener.tls.acme_contact;
                if contact.is_empty() || !contact.starts_with("mailto:") {
                    errors.push(ValidationError::AcmeContactInvalid {
                        bind_addr: listener.bind_addr.clone(),
                    });
                } else {
                    let email = &contact[7..];
                    if email.is_empty() || !email.contains('@') {
                        errors.push(ValidationError::AcmeContactInvalid {
                            bind_addr: listener.bind_addr.clone(),
                        });
                    }
                }
            }
            "manual" => {
                let cert_empty = listener.tls.cert_path.is_empty();
                let key_empty = listener.tls.key_path.is_empty();
                if cert_empty || key_empty {
                    errors.push(ValidationError::ManualCertMissing {
                        bind_addr: listener.bind_addr.clone(),
                    });
                } else {
                    let cert_path = Path::new(&listener.tls.cert_path);
                    if !cert_path.exists() {
                        errors.push(ValidationError::CertPathNotReadable {
                            bind_addr: listener.bind_addr.clone(),
                            path: listener.tls.cert_path.clone(),
                            reason: "file does not exist".to_string(),
                        });
                    }
                    let key_path = Path::new(&listener.tls.key_path);
                    if !key_path.exists() {
                        errors.push(ValidationError::KeyPathNotReadable {
                            bind_addr: listener.bind_addr.clone(),
                            path: listener.tls.key_path.clone(),
                            reason: "file does not exist".to_string(),
                        });
                    }
                }
            }
            _ => {}
        }
    }

    // Health check always binds to 127.0.0.1 (hardcoded in src/health.rs), so this
    // conflict check is conservative — it warns even when the health check port
    // wouldn't actually conflict (e.g., health check on 127.0.0.1:80 vs listener
    // on 203.0.113.10:80). This is acceptable for Phase 1.
    if static_config.health_check_port > 0 {
        for listener in &static_config.listeners {
            if static_config.health_check_port == listener.https_port {
                errors.push(ValidationError::HealthCheckPortConflict {
                    health_check_port: static_config.health_check_port,
                    bind_addr: listener.bind_addr.clone(),
                    port: listener.https_port,
                });
            }
            if listener.http_port > 0 && static_config.health_check_port == listener.http_port {
                errors.push(ValidationError::HealthCheckPortConflict {
                    health_check_port: static_config.health_check_port,
                    bind_addr: listener.bind_addr.clone(),
                    port: listener.http_port,
                });
            }
        }
    }

    let mut site_hosts: HashSet<String> = HashSet::new();

    for listener in &static_config.listeners {
        for site in &listener.sites {
            if site.host.is_empty() {
                errors.push(ValidationError::SiteHostEmpty {
                    host: String::new(),
                });
            }

            if site.upstream.is_empty() {
                errors.push(ValidationError::SiteUpstreamEmpty {
                    host: site.host.clone(),
                });
            }

            let normalized_host = site.host.to_lowercase();

            if !site_hosts.insert(normalized_host.clone()) {
                errors.push(ValidationError::DuplicateSiteHost {
                    host: normalized_host,
                });
            }

            if site.host.contains(':') {
                errors.push(ValidationError::SiteHostContainsPort {
                    host: site.host.clone(),
                });
            }

            if !is_valid_hostname(&site.host) {
                errors.push(ValidationError::SiteHostInvalid {
                    host: site.host.clone(),
                });
            }

            if !site.upstream.is_empty() && !is_valid_upstream(&site.upstream) {
                errors.push(ValidationError::UpstreamInvalid {
                    host: site.host.clone(),
                    upstream: site.upstream.clone(),
                });
            }

            if site.upstream_scheme != "http" && site.upstream_scheme != "https" {
                errors.push(ValidationError::UpstreamSchemeInvalid {
                    host: site.host.clone(),
                    scheme: site.upstream_scheme.clone(),
                });
            }
        }
    }

    if dynamic_config.rate_limit.requests_per_second == 0 {
        errors.push(ValidationError::RequestsPerSecondZero { value: 0 });
    }

    if dynamic_config.body.limit_bytes == 0 {
        errors.push(ValidationError::BodyLimitBytesZero { value: 0 });
    }

    for site in &dynamic_config.sites {
        if site.hsts_preload && site.hsts_max_age_secs == 0 {
            errors.push(ValidationError::HstsPreloadRequiresMaxAge {
                host: site.host.clone(),
            });
        }
    }

    if !static_config.admin_key_path.is_empty() {
        let path = static_config.admin_key_path.as_str();
        if !path.starts_with('/') {
            errors.push(ValidationError::AdminKeyPathNotAbsolute {
                path: static_config.admin_key_path.clone(),
            });
        } else if path.contains("..") {
            errors.push(ValidationError::AdminKeyPathTraversal {
                path: static_config.admin_key_path.clone(),
            });
        }
    }

    if static_config.connection_idle_timeout_secs == 0 {
        errors.push(ValidationError::ConnectionIdleTimeoutZero {
            value: static_config.connection_idle_timeout_secs,
        });
    }

    if static_config.tls_handshake_timeout_secs == 0 {
        errors.push(ValidationError::TlsHandshakeTimeoutZero {
            value: static_config.tls_handshake_timeout_secs,
        });
    }

    if static_config.max_connections == 0 {
        errors.push(ValidationError::MaxConnectionsZero {
            value: static_config.max_connections,
        });
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    if host.contains(':') {
        return false;
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    if host.starts_with('-') || host.ends_with('-') {
        return false;
    }
    if host.contains('.') {
        for label in host.split('.') {
            if label.is_empty() {
                return false;
            }
            if label.starts_with('-') || label.ends_with('-') {
                return false;
            }
            if !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                return false;
            }
        }
        true
    } else {
        host.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    }
}

fn is_valid_upstream(upstream: &str) -> bool {
    if let Some(idx) = upstream.rfind(':') {
        let host_part = &upstream[..idx];
        let port_str = &upstream[idx + 1..];
        if host_part.is_empty() {
            return false;
        }
        if upstream.starts_with("http://") || upstream.starts_with("https://") {
            return false;
        }
        let port: u16 = match port_str.parse() {
            Ok(p) => p,
            Err(_) => return false,
        };
        if port == 0 {
            return false;
        }
        if host_part.starts_with('[') && host_part.ends_with(']') {
            let inner = &host_part[1..host_part.len() - 1];
            inner.parse::<std::net::Ipv6Addr>().is_ok()
        } else {
            host_part.parse::<std::net::IpAddr>().is_ok() || is_valid_hostname(host_part)
        }
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::dynamic_config::{BodyConfig, DynamicConfig, RateLimitConfig, SiteConfig};
    use crate::config::static_config::{ListenerConfig, LoggingConfig, StaticConfig, TlsConfig};
    use crate::tls::chain::DEFAULT_MAX_SERVED_CHAIN_CERTS;
    use std::fs;

    fn valid_static_config() -> StaticConfig {
        StaticConfig {
            listeners: vec![ListenerConfig {
                bind_addr: "127.0.0.1".to_string(),
                http_port: 80,
                https_port: 443,
                tls: TlsConfig {
                    mode: "manual".to_string(),
                    acme_domains: vec![],
                    acme_cache_dir: String::new(),
                    acme_directory: "production".to_string(),
                    acme_contact: String::new(),
                    max_served_chain_certs: 3,
                    cert_path: String::new(),
                    key_path: String::new(),
                },
                sites: vec![],
            }],
            allow_wildcard_bind: false,
            health_check_port: 9900,
            admin_key_path: "/etc/reverse-proxy/admin-key".to_string(),
            shutdown_timeout_secs: 30,
            connection_idle_timeout_secs: 60,
            tls_handshake_timeout_secs: 10,
            max_connections: 1024,
            logging: LoggingConfig::default(),
        }
    }

    fn valid_dynamic_config() -> DynamicConfig {
        DynamicConfig::from_sites(
            vec![SiteConfig {
                host: "test.local".to_string(),
                upstream: "127.0.0.1:8080".to_string(),
                ..Default::default()
            }],
            RateLimitConfig {
                requests_per_second: 10,
                burst: 20,
            },
            BodyConfig {
                limit_bytes: 104857600,
            },
        )
    }

    fn make_static_with_sites(sites: Vec<SiteConfig>, tls: TlsConfig) -> StaticConfig {
        StaticConfig {
            listeners: vec![ListenerConfig {
                bind_addr: "127.0.0.1".to_string(),
                http_port: 80,
                https_port: 443,
                tls,
                sites,
            }],
            allow_wildcard_bind: false,
            health_check_port: 9900,
            admin_key_path: "/etc/reverse-proxy/admin-key".to_string(),
            shutdown_timeout_secs: 30,
            connection_idle_timeout_secs: 60,
            tls_handshake_timeout_secs: 10,
            max_connections: 1024,
            logging: LoggingConfig::default(),
        }
    }

    fn make_acme_tls() -> TlsConfig {
        TlsConfig {
            mode: "acme".to_string(),
            acme_domains: vec!["test.local".to_string()],
            acme_cache_dir: "/tmp/acme-cache".to_string(),
            acme_directory: "production".to_string(),
            acme_contact: "mailto:admin@example.com".to_string(),
            max_served_chain_certs: 3,
            cert_path: String::new(),
            key_path: String::new(),
        }
    }

    fn make_manual_tls(cert: &str, key: &str) -> TlsConfig {
        TlsConfig {
            mode: "manual".to_string(),
            acme_domains: vec![],
            acme_cache_dir: String::new(),
            acme_directory: "production".to_string(),
            acme_contact: String::new(),
            max_served_chain_certs: 3,
            cert_path: cert.to_string(),
            key_path: key.to_string(),
        }
    }

    #[test]
    fn rule1_no_listeners() {
        let mut config = valid_static_config();
        config.listeners = vec![];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::NoListeners)));
    }

    #[test]
    fn rule2_wildcard_bind_rejected() {
        let mut config = valid_static_config();
        config.listeners[0].bind_addr = "0.0.0.0".to_string();
        config.listeners[0].tls = make_acme_tls();
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::WildcardBindNotAllowed { .. })));
    }

    #[test]
    fn rule2_wildcard_bind_allowed_by_config_flag() {
        let mut config = valid_static_config();
        config.listeners[0].bind_addr = "0.0.0.0".to_string();
        config.allow_wildcard_bind = true;
        config.listeners[0].tls = make_acme_tls();
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_ok());
    }

    #[test]
    fn rule2_wildcard_bind_allowed_by_cli_flag() {
        let mut config = valid_static_config();
        config.listeners[0].bind_addr = "0.0.0.0".to_string();
        config.listeners[0].tls = make_acme_tls();
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, true);
        assert!(result.is_ok());
    }

    #[test]
    fn rule2_wildcard_bind_or_logic() {
        let mut config = valid_static_config();
        config.listeners[0].bind_addr = "0.0.0.0".to_string();
        config.listeners[0].tls = make_acme_tls();
        config.allow_wildcard_bind = false;
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, true);
        assert!(result.is_ok());
    }

    #[test]
    fn rule3_duplicate_https_bind() {
        let mut config = valid_static_config();
        config.listeners = vec![
            ListenerConfig {
                bind_addr: "127.0.0.1".to_string(),
                http_port: 80,
                https_port: 443,
                tls: make_acme_tls(),
                sites: vec![],
            },
            ListenerConfig {
                bind_addr: "127.0.0.1".to_string(),
                http_port: 8080,
                https_port: 443,
                tls: make_acme_tls(),
                sites: vec![],
            },
        ];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::DuplicateHttpsBind { .. })));
    }

    #[test]
    fn rule4_acme_domains_empty() {
        let mut config = valid_static_config();
        config.listeners[0].tls = TlsConfig {
            mode: "acme".to_string(),
            acme_domains: vec![],
            acme_cache_dir: "/tmp/cache".to_string(),
            acme_directory: "production".to_string(),
            acme_contact: "mailto:admin@example.com".to_string(),
            max_served_chain_certs: 3,
            cert_path: String::new(),
            key_path: String::new(),
        };
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::AcmeDomainsEmpty { .. })));
    }

    #[test]
    fn rule5_manual_cert_missing() {
        let mut config = valid_static_config();
        config.listeners[0].tls = TlsConfig {
            mode: "manual".to_string(),
            acme_domains: vec![],
            acme_cache_dir: String::new(),
            acme_directory: "production".to_string(),
            acme_contact: String::new(),
            max_served_chain_certs: 3,
            cert_path: String::new(),
            key_path: String::new(),
        };
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::ManualCertMissing { .. })));
    }

    #[test]
    fn rule5_cert_path_not_readable() {
        let mut config = valid_static_config();
        config.listeners[0].tls = make_manual_tls("/nonexistent/cert.pem", "/nonexistent/key.pem");
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::CertPathNotReadable { .. })));
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::KeyPathNotReadable { .. })));
    }

    #[test]
    fn rule5_cert_path_readable() {
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        fs::write(&cert_path, "cert").unwrap();
        fs::write(&key_path, "key").unwrap();

        let mut config = valid_static_config();
        config.listeners[0].tls =
            make_manual_tls(cert_path.to_str().unwrap(), key_path.to_str().unwrap());
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_ok());
    }

    #[test]
    fn rule6_site_host_empty() {
        let mut config = valid_static_config();
        config.listeners[0].tls = make_acme_tls();
        config.listeners[0].sites = vec![SiteConfig {
            host: String::new(),
            upstream: "127.0.0.1:8080".to_string(),
            ..valid_dynamic_config().sites[0].clone()
        }];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::SiteHostEmpty { .. })));
    }

    #[test]
    fn rule6_site_upstream_empty() {
        let mut config = valid_static_config();
        config.listeners[0].tls = make_acme_tls();
        config.listeners[0].sites = vec![SiteConfig {
            host: "test.local".to_string(),
            upstream: String::new(),
            ..valid_dynamic_config().sites[0].clone()
        }];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::SiteUpstreamEmpty { .. })));
    }

    #[test]
    fn rule7_duplicate_site_host() {
        let mut config = valid_static_config();
        config.listeners = vec![
            ListenerConfig {
                bind_addr: "127.0.0.1".to_string(),
                http_port: 80,
                https_port: 443,
                tls: make_acme_tls(),
                sites: vec![SiteConfig {
                    host: "test.local".to_string(),
                    upstream: "127.0.0.1:8080".to_string(),
                    ..Default::default()
                }],
            },
            ListenerConfig {
                bind_addr: "127.0.0.2".to_string(),
                http_port: 80,
                https_port: 443,
                tls: make_acme_tls(),
                sites: vec![SiteConfig {
                    host: "test.local".to_string(),
                    upstream: "127.0.0.1:9090".to_string(),
                    ..Default::default()
                }],
            },
        ];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::DuplicateSiteHost { .. })));
    }

    #[test]
    fn rule8_requests_per_second_zero() {
        let config = valid_static_config();
        let mut dynamic = valid_dynamic_config();
        dynamic.rate_limit.requests_per_second = 0;
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::RequestsPerSecondZero { .. })));
    }

    #[test]
    fn rule9_body_limit_bytes_zero() {
        let config = valid_static_config();
        let mut dynamic = valid_dynamic_config();
        dynamic.body.limit_bytes = 0;
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::BodyLimitBytesZero { .. })));
    }

    #[test]
    fn rule10_duplicate_http_bind() {
        let mut config = valid_static_config();
        config.listeners = vec![
            ListenerConfig {
                bind_addr: "127.0.0.1".to_string(),
                http_port: 80,
                https_port: 443,
                tls: make_acme_tls(),
                sites: vec![],
            },
            ListenerConfig {
                bind_addr: "127.0.0.1".to_string(),
                http_port: 80,
                https_port: 8443,
                tls: make_acme_tls(),
                sites: vec![],
            },
        ];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::DuplicateHttpBind { .. })));
    }

    #[test]
    fn rule11_http_and_https_port_same() {
        let mut config = valid_static_config();
        config.listeners[0].http_port = 443;
        config.listeners[0].https_port = 443;
        config.listeners[0].tls = make_acme_tls();
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::HttpsAndHttpPortSame { .. })));
    }

    #[test]
    fn rule12_https_port_zero() {
        let mut config = valid_static_config();
        config.listeners[0].https_port = 0;
        config.listeners[0].tls = make_acme_tls();
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::HttpsPortInvalid { .. })));
    }

    #[test]
    fn rule13_http_port_disabled_valid() {
        let mut config = valid_static_config();
        config.listeners[0].http_port = 0;
        config.listeners[0].tls = make_acme_tls();
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_ok());
    }

    #[test]
    fn rule14_health_check_port_conflict() {
        let mut config = valid_static_config();
        config.health_check_port = 443;
        config.listeners[0].tls = make_acme_tls();
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::HealthCheckPortConflict { .. })));
    }

    #[test]
    fn rule14_health_check_port_conflict_with_http() {
        let mut config = valid_static_config();
        config.health_check_port = 80;
        config.listeners[0].tls = make_acme_tls();
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::HealthCheckPortConflict { .. })));
    }

    #[test]
    fn rule15_site_host_contains_port() {
        let mut config = valid_static_config();
        config.listeners[0].tls = make_acme_tls();
        config.listeners[0].sites = vec![SiteConfig {
            host: "test.local:443".to_string(),
            upstream: "127.0.0.1:8080".to_string(),
            ..valid_dynamic_config().sites[0].clone()
        }];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::SiteHostContainsPort { .. })));
    }

    #[test]
    fn rule16_site_host_is_ip() {
        let mut config = valid_static_config();
        config.listeners[0].tls = make_acme_tls();
        config.listeners[0].sites = vec![SiteConfig {
            host: "127.0.0.1".to_string(),
            upstream: "127.0.0.1:8080".to_string(),
            ..valid_dynamic_config().sites[0].clone()
        }];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::SiteHostInvalid { .. })));
    }

    #[test]
    fn rule16_hostname_normalized_lowercase() {
        let mut config = valid_static_config();
        config.listeners = vec![
            ListenerConfig {
                bind_addr: "127.0.0.1".to_string(),
                http_port: 80,
                https_port: 443,
                tls: make_acme_tls(),
                sites: vec![SiteConfig {
                    host: "Test.Local".to_string(),
                    upstream: "127.0.0.1:8080".to_string(),
                    ..valid_dynamic_config().sites[0].clone()
                }],
            },
            ListenerConfig {
                bind_addr: "127.0.0.2".to_string(),
                http_port: 80,
                https_port: 443,
                tls: make_acme_tls(),
                sites: vec![SiteConfig {
                    host: "test.local".to_string(),
                    upstream: "127.0.0.1:9090".to_string(),
                    ..valid_dynamic_config().sites[0].clone()
                }],
            },
        ];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::DuplicateSiteHost { .. })));
    }

    #[test]
    fn rule17_upstream_missing_port() {
        let mut config = valid_static_config();
        config.listeners[0].tls = make_acme_tls();
        config.listeners[0].sites = vec![SiteConfig {
            host: "test.local".to_string(),
            upstream: "gitea".to_string(),
            ..valid_dynamic_config().sites[0].clone()
        }];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::UpstreamInvalid { .. })));
    }

    #[test]
    fn rule17_upstream_with_scheme() {
        let mut config = valid_static_config();
        config.listeners[0].tls = make_acme_tls();
        config.listeners[0].sites = vec![SiteConfig {
            host: "test.local".to_string(),
            upstream: "http://gitea:3000".to_string(),
            ..valid_dynamic_config().sites[0].clone()
        }];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::UpstreamInvalid { .. })));
    }

    #[test]
    fn rule17_upstream_port_zero() {
        let mut config = valid_static_config();
        config.listeners[0].tls = make_acme_tls();
        config.listeners[0].sites = vec![SiteConfig {
            host: "test.local".to_string(),
            upstream: "gitea:0".to_string(),
            ..valid_dynamic_config().sites[0].clone()
        }];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::UpstreamInvalid { .. })));
    }

    #[test]
    fn rule18_upstream_scheme_invalid() {
        let mut config = valid_static_config();
        config.listeners[0].tls = make_acme_tls();
        config.listeners[0].sites = vec![SiteConfig {
            host: "test.local".to_string(),
            upstream: "127.0.0.1:8080".to_string(),
            upstream_scheme: "ftp".to_string(),
            ..valid_dynamic_config().sites[0].clone()
        }];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::UpstreamSchemeInvalid { .. })));
    }

    #[test]
    fn rule19_acme_contact_empty() {
        let mut config = valid_static_config();
        config.listeners[0].tls = TlsConfig {
            mode: "acme".to_string(),
            acme_domains: vec!["test.local".to_string()],
            acme_cache_dir: "/tmp/cache".to_string(),
            acme_directory: "production".to_string(),
            acme_contact: String::new(),
            max_served_chain_certs: 3,
            cert_path: String::new(),
            key_path: String::new(),
        };
        config.listeners[0].sites = vec![SiteConfig {
            host: "test.local".to_string(),
            upstream: "127.0.0.1:8080".to_string(),
            ..valid_dynamic_config().sites[0].clone()
        }];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::AcmeContactInvalid { .. })));
    }

    #[test]
    fn rule19_acme_contact_not_mailto() {
        let mut config = valid_static_config();
        config.listeners[0].tls = TlsConfig {
            mode: "acme".to_string(),
            acme_domains: vec!["test.local".to_string()],
            acme_cache_dir: "/tmp/cache".to_string(),
            acme_directory: "production".to_string(),
            acme_contact: "admin@example.com".to_string(),
            max_served_chain_certs: 3,
            cert_path: String::new(),
            key_path: String::new(),
        };
        config.listeners[0].sites = vec![SiteConfig {
            host: "test.local".to_string(),
            upstream: "127.0.0.1:8080".to_string(),
            ..valid_dynamic_config().sites[0].clone()
        }];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::AcmeContactInvalid { .. })));
    }

    #[test]
    fn rule19_acme_contact_valid_mailto() {
        let mut config = valid_static_config();
        config.listeners[0].tls = TlsConfig {
            mode: "acme".to_string(),
            acme_domains: vec!["test.local".to_string()],
            acme_cache_dir: "/tmp/cache".to_string(),
            acme_directory: "production".to_string(),
            acme_contact: "mailto:admin@example.com".to_string(),
            max_served_chain_certs: 3,
            cert_path: String::new(),
            key_path: String::new(),
        };
        config.listeners[0].sites = vec![SiteConfig {
            host: "test.local".to_string(),
            upstream: "127.0.0.1:8080".to_string(),
            ..valid_dynamic_config().sites[0].clone()
        }];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_ok());
    }

    #[test]
    fn rule19_acme_contact_mailto_empty_email() {
        let mut config = valid_static_config();
        config.listeners[0].tls = TlsConfig {
            mode: "acme".to_string(),
            acme_domains: vec!["test.local".to_string()],
            acme_cache_dir: "/tmp/cache".to_string(),
            acme_directory: "production".to_string(),
            acme_contact: "mailto:".to_string(),
            max_served_chain_certs: 3,
            cert_path: String::new(),
            key_path: String::new(),
        };
        config.listeners[0].sites = vec![SiteConfig {
            host: "test.local".to_string(),
            upstream: "127.0.0.1:8080".to_string(),
            ..valid_dynamic_config().sites[0].clone()
        }];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::AcmeContactInvalid { .. })));
    }

    #[test]
    fn rule19_acme_contact_mailto_no_at_sign() {
        let mut config = valid_static_config();
        config.listeners[0].tls = TlsConfig {
            mode: "acme".to_string(),
            acme_domains: vec!["test.local".to_string()],
            acme_cache_dir: "/tmp/cache".to_string(),
            acme_directory: "production".to_string(),
            acme_contact: "mailto:user".to_string(),
            max_served_chain_certs: 3,
            cert_path: String::new(),
            key_path: String::new(),
        };
        config.listeners[0].sites = vec![SiteConfig {
            host: "test.local".to_string(),
            upstream: "127.0.0.1:8080".to_string(),
            ..valid_dynamic_config().sites[0].clone()
        }];
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::AcmeContactInvalid { .. })));
    }

    #[test]
    fn valid_config_passes() {
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        fs::write(&cert_path, "cert").unwrap();
        fs::write(&key_path, "key").unwrap();

        let config = make_static_with_sites(
            vec![SiteConfig {
                host: "test.local".to_string(),
                upstream: "127.0.0.1:8080".to_string(),
                ..Default::default()
            }],
            make_manual_tls(cert_path.to_str().unwrap(), key_path.to_str().unwrap()),
        );
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_ok());
    }

    #[test]
    fn collects_all_errors() {
        let config = StaticConfig {
            listeners: vec![],
            allow_wildcard_bind: false,
            health_check_port: 9900,
            admin_key_path: "/etc/reverse-proxy/admin-key".to_string(),
            shutdown_timeout_secs: 30,
            connection_idle_timeout_secs: 60,
            tls_handshake_timeout_secs: 10,
            max_connections: 1024,
            logging: LoggingConfig::default(),
        };
        let mut dynamic = valid_dynamic_config();
        dynamic.rate_limit.requests_per_second = 0;
        dynamic.body.limit_bytes = 0;
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors.len() >= 3);
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::NoListeners)));
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::RequestsPerSecondZero { .. })));
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::BodyLimitBytesZero { .. })));
    }

    #[test]
    fn rule5_only_cert_missing() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("key.pem");
        fs::write(&key_path, "key").unwrap();

        let mut config = valid_static_config();
        config.listeners[0].tls =
            make_manual_tls("/nonexistent/cert.pem", key_path.to_str().unwrap());
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::CertPathNotReadable { .. })));
        assert!(!errors
            .iter()
            .any(|e| matches!(e, ValidationError::KeyPathNotReadable { .. })));
    }

    #[test]
    fn rule5_only_key_missing() {
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("cert.pem");
        fs::write(&cert_path, "cert").unwrap();

        let mut config = valid_static_config();
        config.listeners[0].tls =
            make_manual_tls(cert_path.to_str().unwrap(), "/nonexistent/key.pem");
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(!errors
            .iter()
            .any(|e| matches!(e, ValidationError::CertPathNotReadable { .. })));
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::KeyPathNotReadable { .. })));
    }

    #[test]
    fn rule17_upstream_valid_hostname() {
        assert!(is_valid_upstream("gitea:3000"));
    }

    #[test]
    fn rule17_upstream_valid_ipv4() {
        assert!(is_valid_upstream("127.0.0.1:3000"));
    }

    #[test]
    fn rule17_upstream_valid_ipv6_bracket() {
        assert!(is_valid_upstream("[::1]:3000"));
    }

    #[test]
    fn rule17_upstream_valid_ipv6_bracket_full() {
        assert!(is_valid_upstream("[2001:db8::1]:8080"));
    }

    #[test]
    fn rule17_upstream_invalid_hostname_chars() {
        assert!(!is_valid_upstream("!!!bad!!!:3000"));
    }

    #[test]
    fn rule17_upstream_invalid_special_chars() {
        assert!(!is_valid_upstream("@#$%:8080"));
    }

    #[test]
    fn rule17_upstream_empty_host() {
        assert!(!is_valid_upstream(":3000"));
    }

    #[test]
    fn rule17_upstream_invalid_ipv6_bracket() {
        assert!(!is_valid_upstream("[notipv6]:3000"));
    }

    #[test]
    fn rule17_upstream_hostname_with_dots() {
        assert!(is_valid_upstream("app.example.com:8080"));
    }

    #[test]
    fn admin_key_path_empty_is_valid() {
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        fs::write(&cert_path, "cert").unwrap();
        fs::write(&key_path, "key").unwrap();

        let config = make_static_with_sites(
            vec![SiteConfig {
                host: "test.local".to_string(),
                upstream: "127.0.0.1:8080".to_string(),
                ..Default::default()
            }],
            make_manual_tls(cert_path.to_str().unwrap(), key_path.to_str().unwrap()),
        );
        let dynamic = valid_dynamic_config();
        let result = validate(
            &StaticConfig {
                admin_key_path: String::new(),
                ..config
            },
            &dynamic,
            false,
        );
        assert!(result.is_ok());
    }

    #[test]
    fn admin_key_path_absolute_is_valid() {
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        fs::write(&cert_path, "cert").unwrap();
        fs::write(&key_path, "key").unwrap();

        let config = make_static_with_sites(
            vec![SiteConfig {
                host: "test.local".to_string(),
                upstream: "127.0.0.1:8080".to_string(),
                ..Default::default()
            }],
            make_manual_tls(cert_path.to_str().unwrap(), key_path.to_str().unwrap()),
        );
        let dynamic = valid_dynamic_config();
        let result = validate(
            &StaticConfig {
                admin_key_path: "/etc/reverse-proxy/admin-key".to_string(),
                ..config
            },
            &dynamic,
            false,
        );
        assert!(result.is_ok());
    }

    #[test]
    fn admin_key_path_relative_is_invalid() {
        let config = valid_static_config();
        let dynamic = valid_dynamic_config();
        let result = validate(
            &StaticConfig {
                admin_key_path: "relative/path/admin-key".to_string(),
                ..config
            },
            &dynamic,
            false,
        );
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::AdminKeyPathNotAbsolute { .. })));
    }

    #[test]
    fn admin_key_path_traversal_is_invalid() {
        let config = valid_static_config();
        let dynamic = valid_dynamic_config();
        let result = validate(
            &StaticConfig {
                admin_key_path: "/etc/../etc/admin-key".to_string(),
                ..config
            },
            &dynamic,
            false,
        );
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::AdminKeyPathTraversal { .. })));
    }

    #[test]
    fn rule_connection_idle_timeout_zero_rejected() {
        let mut config = valid_static_config();
        config.connection_idle_timeout_secs = 0;
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::ConnectionIdleTimeoutZero { value: 0 })));
    }

    #[test]
    fn rule_tls_handshake_timeout_zero_rejected() {
        let mut config = valid_static_config();
        config.tls_handshake_timeout_secs = 0;
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::TlsHandshakeTimeoutZero { value: 0 })));
    }

    #[test]
    fn rule_max_connections_zero_rejected() {
        let mut config = valid_static_config();
        config.max_connections = 0;
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::MaxConnectionsZero { value: 0 })));
    }

    #[test]
    fn rule_max_served_chain_certs_zero_rejected() {
        let mut config = valid_static_config();
        config.listeners[0].tls.max_served_chain_certs = 0;
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors.iter().any(
            |e| matches!(e, ValidationError::MaxServedChainCertsZero { value: 0, .. })
        ));
    }

    #[test]
    fn rule_max_served_chain_certs_too_large_rejected() {
        let mut config = valid_static_config();
        config.listeners[0].tls.max_served_chain_certs = 17;
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors.iter().any(
            |e| matches!(e, ValidationError::MaxServedChainCertsTooLarge { value: 17, .. })
        ));
    }

    #[test]
    fn rule_max_served_chain_certs_default_and_bounds_valid() {
        let mut config = valid_static_config();
        assert_eq!(
            config.listeners[0].tls.max_served_chain_certs,
            DEFAULT_MAX_SERVED_CHAIN_CERTS
        );
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        fs::write(&cert_path, "cert").unwrap();
        fs::write(&key_path, "key").unwrap();
        config.listeners[0].tls = make_manual_tls(
            cert_path.to_str().unwrap(),
            key_path.to_str().unwrap(),
        );
        config.listeners[0].tls.max_served_chain_certs = 1;
        let dynamic = valid_dynamic_config();
        assert!(validate(&config, &dynamic, false).is_ok());
        config.listeners[0].tls.max_served_chain_certs = 16;
        assert!(validate(&config, &dynamic, false).is_ok());
    }

    #[test]
    fn rule20_acme_site_host_uncovered_rejected() {
        let config = make_static_with_sites(
            vec![SiteConfig {
                host: "other.example.com".to_string(),
                upstream: "127.0.0.1:8080".to_string(),
                ..valid_dynamic_config().sites[0].clone()
            }],
            make_acme_tls(),
        );
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        let uncovered: Vec<_> = errors
            .iter()
            .filter(|e| matches!(e, ValidationError::AcmeSiteHostUncovered { .. }))
            .collect();
        assert_eq!(uncovered.len(), 1);
        let msg = uncovered[0].to_string();
        assert!(msg.contains("other.example.com"), "message: {msg}");
        assert!(msg.contains("127.0.0.1"), "message: {msg}");
    }

    #[test]
    fn rule20_acme_site_host_covered_accepted() {
        let config = make_static_with_sites(
            vec![SiteConfig {
                host: "test.local".to_string(),
                upstream: "127.0.0.1:8080".to_string(),
                ..valid_dynamic_config().sites[0].clone()
            }],
            make_acme_tls(),
        );
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_ok());
    }

    #[test]
    fn rule20_acme_site_host_case_insensitive_match_accepted() {
        let config = make_static_with_sites(
            vec![SiteConfig {
                host: "Test.Local".to_string(),
                upstream: "127.0.0.1:8080".to_string(),
                ..valid_dynamic_config().sites[0].clone()
            }],
            make_acme_tls(),
        );
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_ok());
    }

    #[test]
    fn rule20_manual_mode_site_host_exempt() {
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        fs::write(&cert_path, "cert").unwrap();
        fs::write(&key_path, "key").unwrap();

        let config = make_static_with_sites(
            vec![SiteConfig {
                host: "uncovered.example.com".to_string(),
                upstream: "127.0.0.1:8080".to_string(),
                ..valid_dynamic_config().sites[0].clone()
            }],
            make_manual_tls(cert_path.to_str().unwrap(), key_path.to_str().unwrap()),
        );
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_ok());
    }

    #[test]
    fn rule20_mixed_listeners_only_uncovered_acme_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        fs::write(&cert_path, "cert").unwrap();
        fs::write(&key_path, "key").unwrap();

        let config = StaticConfig {
            listeners: vec![
                ListenerConfig {
                    bind_addr: "127.0.0.1".to_string(),
                    http_port: 80,
                    https_port: 443,
                    tls: make_acme_tls(),
                    sites: vec![SiteConfig {
                        host: "test.local".to_string(),
                        upstream: "127.0.0.1:8080".to_string(),
                        ..Default::default()
                    }],
                },
                ListenerConfig {
                    bind_addr: "127.0.0.2".to_string(),
                    http_port: 80,
                    https_port: 444,
                    tls: make_acme_tls(),
                    sites: vec![SiteConfig {
                        host: "other.example.com".to_string(),
                        upstream: "127.0.0.1:9090".to_string(),
                        ..Default::default()
                    }],
                },
                ListenerConfig {
                    bind_addr: "127.0.0.3".to_string(),
                    http_port: 80,
                    https_port: 445,
                    tls: make_manual_tls(cert_path.to_str().unwrap(), key_path.to_str().unwrap()),
                    sites: vec![SiteConfig {
                        host: "uncovered.example.com".to_string(),
                        upstream: "127.0.0.1:9091".to_string(),
                        ..Default::default()
                    }],
                },
            ],
            allow_wildcard_bind: false,
            health_check_port: 9900,
            admin_key_path: "/etc/reverse-proxy/admin-key".to_string(),
            shutdown_timeout_secs: 30,
            connection_idle_timeout_secs: 60,
            tls_handshake_timeout_secs: 10,
            max_connections: 1024,
            logging: LoggingConfig::default(),
        };
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        let uncovered: Vec<_> = errors
            .iter()
            .filter(|e| matches!(e, ValidationError::AcmeSiteHostUncovered { .. }))
            .collect();
        assert_eq!(uncovered.len(), 1);
        let msg = uncovered[0].to_string();
        assert!(msg.contains("other.example.com"), "message: {msg}");
        assert!(msg.contains("127.0.0.2"), "message: {msg}");
    }

    #[test]
    fn rule20_acme_multiple_sites_all_uncovered_rejected() {
        let mut config = make_static_with_sites(
            vec![SiteConfig {
                host: "a.example.com".to_string(),
                upstream: "127.0.0.1:8080".to_string(),
                ..valid_dynamic_config().sites[0].clone()
            }],
            make_acme_tls(),
        );
        config.listeners[0].sites.push(SiteConfig {
            host: "b.example.com".to_string(),
            upstream: "127.0.0.1:8080".to_string(),
            ..valid_dynamic_config().sites[0].clone()
        });
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        let uncovered: Vec<_> = errors
            .iter()
            .filter(|e| matches!(e, ValidationError::AcmeSiteHostUncovered { .. }))
            .collect();
        assert_eq!(uncovered.len(), 2);
    }

    #[test]
    fn rule20_acme_empty_domains_skips_site_check() {
        let config = make_static_with_sites(
            vec![SiteConfig {
                host: "test.local".to_string(),
                upstream: "127.0.0.1:8080".to_string(),
                ..valid_dynamic_config().sites[0].clone()
            }],
            TlsConfig {
                mode: "acme".to_string(),
                acme_domains: vec![],
                acme_cache_dir: "/tmp/cache".to_string(),
                acme_directory: "production".to_string(),
                acme_contact: "mailto:admin@example.com".to_string(),
                max_served_chain_certs: 3,
                cert_path: String::new(),
                key_path: String::new(),
            },
        );
        let dynamic = valid_dynamic_config();
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::AcmeDomainsEmpty { .. })));
        assert!(!errors
            .iter()
            .any(|e| matches!(e, ValidationError::AcmeSiteHostUncovered { .. })));
    }

    #[test]
    fn rule26_hsts_preload_without_max_age_rejected() {
        let config = valid_static_config();
        let mut dynamic = valid_dynamic_config();
        dynamic.sites[0].hsts_preload = true;
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        let hsts_errors: Vec<_> = errors
            .iter()
            .filter(|e| matches!(e, ValidationError::HstsPreloadRequiresMaxAge { .. }))
            .collect();
        assert_eq!(hsts_errors.len(), 1);
        let msg = hsts_errors[0].to_string();
        assert!(msg.contains("test.local"), "message: {msg}");
        assert!(msg.contains("hsts_max_age_secs"), "message: {msg}");
    }

    #[test]
    fn rule26_hsts_preload_with_max_age_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let config = make_static_with_sites(
            vec![],
            make_manual_tls(
                &write_temp_cert(dir.path(), "cert.pem"),
                &write_temp_cert(dir.path(), "key.pem"),
            ),
        );
        let mut dynamic = valid_dynamic_config();
        dynamic.sites[0].hsts_max_age_secs = 15552000;
        dynamic.sites[0].hsts_include_subdomains = true;
        dynamic.sites[0].hsts_preload = true;
        let result = validate(&config, &dynamic, false);
        assert!(result.is_ok());
    }

    #[test]
    fn rule26_hsts_preload_with_max_age_zero_rejected() {
        let config = valid_static_config();
        let mut dynamic = valid_dynamic_config();
        dynamic.sites[0].hsts_max_age_secs = 0;
        dynamic.sites[0].hsts_preload = true;
        let result = validate(&config, &dynamic, false);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(errors
            .iter()
            .any(|e| matches!(e, ValidationError::HstsPreloadRequiresMaxAge { .. })));
    }

    #[test]
    fn rule26_hsts_enabled_without_flags_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let config = make_static_with_sites(
            vec![],
            make_manual_tls(
                &write_temp_cert(dir.path(), "cert.pem"),
                &write_temp_cert(dir.path(), "key.pem"),
            ),
        );
        let mut dynamic = valid_dynamic_config();
        dynamic.sites[0].hsts_max_age_secs = 86400;
        let result = validate(&config, &dynamic, false);
        assert!(result.is_ok());
    }

    #[test]
    fn rule26_hsts_absent_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let config = make_static_with_sites(
            vec![],
            make_manual_tls(
                &write_temp_cert(dir.path(), "cert.pem"),
                &write_temp_cert(dir.path(), "key.pem"),
            ),
        );
        let dynamic = valid_dynamic_config();
        assert_eq!(dynamic.sites[0].hsts_max_age_secs, 0);
        assert!(!dynamic.sites[0].hsts_include_subdomains);
        assert!(!dynamic.sites[0].hsts_preload);
        let result = validate(&config, &dynamic, false);
        assert!(result.is_ok());
    }

    fn write_temp_cert(dir: &Path, name: &str) -> String {
        let path = dir.join(name);
        fs::write(&path, "placeholder")
            .map_err(|e| panic!("failed to write {}: {e}", path.display()))
            .ok();
        path.to_string_lossy().to_string()
    }

    #[test]
    fn rule26_hsts_negative_max_age_rejected_by_toml_parser() {
        let site_result = toml::from_str::<SiteConfig>(
            r#"host = "test.local"
upstream = "127.0.0.1:8080"
hsts_max_age_secs = -1"#,
        );
        assert!(site_result.is_err());
    }
}
