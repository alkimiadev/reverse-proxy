use crate::config::dynamic_config::{BodyConfig, DynamicConfig, RateLimitConfig, SiteConfig};
use crate::config::static_config::{ListenerConfig, LoggingConfig, StaticConfig, TlsConfig};

pub fn test_static_config() -> StaticConfig {
    StaticConfig {
        listeners: vec![ListenerConfig {
            bind_addr: "127.0.0.1".to_string(),
            http_port: 80,
            https_port: 443,
            tls: TlsConfig {
                mode: "acme".to_string(),
                acme_domains: vec!["test.local".to_string()],
                acme_cache_dir: "/tmp/acme-cache".to_string(),
                acme_directory: "staging".to_string(),
                acme_contact: "mailto:admin@test.local".to_string(),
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

pub fn test_dynamic_config() -> DynamicConfig {
    DynamicConfig::from_sites(
        vec![SiteConfig {
            host: "test.local".to_string(),
            upstream: "127.0.0.1:8080".to_string(),
            ..SiteConfig::default()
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

pub fn test_site_config_with_hsts(
    host: &str,
    upstream: &str,
    max_age_secs: u64,
    include_subdomains: bool,
    preload: bool,
) -> SiteConfig {
    SiteConfig {
        host: host.to_string(),
        upstream: upstream.to_string(),
        hsts_max_age_secs: max_age_secs,
        hsts_include_subdomains: include_subdomains,
        hsts_preload: preload,
        ..SiteConfig::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::validation::validate;

    #[test]
    fn test_static_config_fixture_is_valid() {
        let config = test_static_config();
        assert!(!config.listeners.is_empty());
        assert_eq!(config.health_check_port, 9900);
    }

    #[test]
    fn test_dynamic_config_fixture_is_valid() {
        let config = test_dynamic_config();
        assert!(!config.sites.is_empty());
        assert_eq!(config.rate_limit.requests_per_second, 10);
        assert_eq!(config.body.limit_bytes, 104857600);
    }

    #[test]
    fn test_fixtures_pass_validation() {
        let static_config = test_static_config();
        let dynamic_config = test_dynamic_config();
        let result = validate(&static_config, &dynamic_config, false);
        assert!(result.is_ok(), "fixtures failed validation: {result:?}");
    }
}
