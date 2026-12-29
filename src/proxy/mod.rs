pub mod body_limit;
pub mod error;
pub mod handler;
pub mod headers;
pub mod hsts;
pub mod upgrade;
pub mod upgrade_h1;

pub use crate::config::dynamic_config::normalize_host;
pub use handler::{create_http_client, create_https_client, create_client_tls_config, proxy_router, ProxyState};
pub use hsts::{hsts_header_value, hsts_middleware, hsts_site_for_host, HSTS_HEADER_NAME};
pub use upgrade::{detect_upgrade_intent, refuse_upgrade, RefusalWarnCoalescer, UpgradeIntent};

use std::sync::Arc;

use arc_swap::ArcSwap;

use crate::config::DynamicConfig;
use crate::rate_limit::RateLimiter;

pub fn build_router(
    proxy_state: Arc<ProxyState>,
    config: Arc<ArcSwap<DynamicConfig>>,
    rate_limiter: Arc<RateLimiter>,
) -> axum::Router {
    let router = proxy_router(proxy_state);
    let router = router_with_body_limit(router, config.clone());
    let router = router_with_rate_limit(router, rate_limiter);
    router_with_hsts(router, config)
}

pub fn router_with_body_limit(
    router: axum::Router,
    config: Arc<ArcSwap<DynamicConfig>>,
) -> axum::Router {
    router.layer(axum::middleware::from_fn_with_state(
        config,
        body_limit::body_limit_middleware,
    ))
}

pub fn router_with_rate_limit(
    router: axum::Router,
    rate_limiter: Arc<RateLimiter>,
) -> axum::Router {
    router.layer(axum::middleware::from_fn_with_state(
        rate_limiter,
        crate::rate_limit::rate_limit_middleware,
    ))
}

pub fn router_with_hsts(
    router: axum::Router,
    config: Arc<ArcSwap<DynamicConfig>>,
) -> axum::Router {
    router.layer(axum::middleware::from_fn_with_state(
        config,
        hsts::hsts_middleware,
    ))
}
