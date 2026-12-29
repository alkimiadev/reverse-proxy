use std::sync::Arc;

use arc_swap::ArcSwap;
use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;

use crate::config::dynamic_config::{normalize_host, DynamicConfig, SiteConfig};

pub const HSTS_HEADER_NAME: HeaderName = HeaderName::from_static("strict-transport-security");

pub fn hsts_policy(site: &SiteConfig) -> Option<&SiteConfig> {
    if site.hsts_max_age_secs > 0 {
        Some(site)
    } else {
        None
    }
}

pub fn hsts_header_value(site: &SiteConfig) -> Option<HeaderValue> {
    let site = hsts_policy(site)?;
    let mut value = format!("max-age={}", site.hsts_max_age_secs);
    if site.hsts_include_subdomains {
        value.push_str("; includeSubDomains");
    }
    if site.hsts_preload {
        value.push_str("; preload");
    }
    HeaderValue::from_str(&value).ok()
}

pub fn hsts_site_for_host<'a>(config: &'a DynamicConfig, host: &str) -> Option<&'a SiteConfig> {
    let normalized = normalize_host(host);
    if normalized.is_empty() {
        return None;
    }

    if let Some(site) = config.lookup(&normalized) {
        if hsts_policy(site).is_some() {
            return Some(site);
        }
    }

    config
        .sites
        .iter()
        .filter(|s| {
            s.hsts_include_subdomains
                && hsts_policy(s).is_some()
                && normalized
                    .strip_suffix(s.host.to_lowercase().as_str())
                    .and_then(|rest| rest.strip_suffix('.'))
                    .is_some()
        })
        .max_by_key(|s| s.host.len())
}

pub async fn hsts_middleware(
    State(config): State<Arc<ArcSwap<DynamicConfig>>>,
    req: Request,
    next: Next,
) -> Response {
    let hsts_value = request_host(&req).and_then(|host| {
        let config = config.load();
        hsts_site_for_host(&config, &host).and_then(hsts_header_value)
    });

    let mut response = next.run(req).await;

    response.headers_mut().remove(HSTS_HEADER_NAME);
    if let Some(value) = hsts_value {
        response.headers_mut().insert(HSTS_HEADER_NAME, value);
    }
    response
}

fn request_host(req: &Request) -> Option<String> {
    req.headers()
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .or_else(|| req.uri().host().map(|s| s.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::dynamic_config::{BodyConfig, RateLimitConfig};

    fn site(host: &str, max_age: u64, include_subdomains: bool, preload: bool) -> SiteConfig {
        SiteConfig {
            host: host.to_string(),
            upstream: "127.0.0.1:8080".to_string(),
            hsts_max_age_secs: max_age,
            hsts_include_subdomains: include_subdomains,
            hsts_preload: preload,
            ..SiteConfig::default()
        }
    }

    fn config_with(sites: Vec<SiteConfig>) -> DynamicConfig {
        DynamicConfig::from_sites(
            sites,
            RateLimitConfig {
                requests_per_second: 10,
                burst: 20,
            },
            BodyConfig {
                limit_bytes: 104857600,
            },
        )
    }

    #[test]
    fn header_value_max_age_only() {
        let s = site("test.local", 86400, false, false);
        let value = hsts_header_value(&s).unwrap();
        assert_eq!(value, "max-age=86400");
    }

    #[test]
    fn header_value_include_subdomains() {
        let s = site("test.local", 86400, true, false);
        let value = hsts_header_value(&s).unwrap();
        assert_eq!(value, "max-age=86400; includeSubDomains");
    }

    #[test]
    fn header_value_include_subdomains_and_preload() {
        let s = site("test.local", 15552000, true, true);
        let value = hsts_header_value(&s).unwrap();
        assert_eq!(value, "max-age=15552000; includeSubDomains; preload");
    }

    #[test]
    fn header_value_preload_flag_only_in_value_no_validation_here() {
        let s = site("test.local", 86400, false, true);
        let value = hsts_header_value(&s).unwrap();
        assert_eq!(value, "max-age=86400; preload");
    }

    #[test]
    fn no_header_when_max_age_zero() {
        let s = site("test.local", 0, true, true);
        assert!(hsts_header_value(&s).is_none());
    }

    #[test]
    fn policy_for_host_exact_match() {
        let config = config_with(vec![site("test.local", 31536000, false, false)]);
        let site = hsts_site_for_host(&config, "test.local").unwrap();
        assert_eq!(site.hsts_max_age_secs, 31536000);
    }

    #[test]
    fn policy_for_host_exact_match_case_and_port_normalized() {
        let config = config_with(vec![site("test.local", 31536000, false, false)]);
        let site = hsts_site_for_host(&config, "TEST.LOCAL:443").unwrap();
        assert_eq!(site.hsts_max_age_secs, 31536000);
    }

    #[test]
    fn policy_for_host_exact_match_hsts_off_falls_through() {
        let config = config_with(vec![
            site("test.local", 0, false, false),
            site("test.parent", 86400, true, false),
        ]);
        let resolved = hsts_site_for_host(&config, "test.local:443");
        assert!(resolved.is_none());
    }

    #[test]
    fn policy_for_unknown_subdomain_inherits_include_subdomains_parent() {
        let config = config_with(vec![site("test.parent", 86400, true, false)]);
        let resolved = hsts_site_for_host(&config, "unknown.test.parent").unwrap();
        assert_eq!(resolved.hsts_max_age_secs, 86400);
        assert!(resolved.hsts_include_subdomains);
    }

    #[test]
    fn policy_for_unknown_subdomain_exact_host_wins() {
        let config = config_with(vec![
            site("a.test.parent", 3600, false, false),
            site("test.parent", 86400, true, false),
        ]);
        let resolved = hsts_site_for_host(&config, "a.test.parent").unwrap();
        assert_eq!(resolved.hsts_max_age_secs, 3600);
    }

    #[test]
    fn policy_for_unknown_subdomain_most_specific_parent_wins() {
        let config = config_with(vec![
            site("test.parent", 86400, true, false),
            site("deep.test.parent", 7200, true, false),
        ]);
        let resolved = hsts_site_for_host(&config, "x.deep.test.parent").unwrap();
        assert_eq!(resolved.hsts_max_age_secs, 7200);
    }

    #[test]
    fn policy_no_inheritance_without_include_subdomains() {
        let config = config_with(vec![site("test.parent", 86400, false, false)]);
        assert!(hsts_site_for_host(&config, "unknown.test.parent").is_none());
    }

    #[test]
    fn policy_unrelated_unknown_host_no_hsts() {
        let config = config_with(vec![site("test.parent", 86400, true, false)]);
        assert!(hsts_site_for_host(&config, "unrelated.host").is_none());
        assert!(hsts_site_for_host(&config, "eviltest.parent").is_none());
    }

    #[test]
    fn policy_empty_host_no_hsts() {
        let config = config_with(vec![site("test.parent", 86400, true, false)]);
        assert!(hsts_site_for_host(&config, "").is_none());
    }

    #[test]
    fn suffix_match_does_not_match_partial_labels() {
        let config = config_with(vec![site("test.parent", 86400, true, false)]);
        assert!(hsts_site_for_host(&config, "test.parent2").is_none());
    }
}
