mod helpers;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use axum::routing::{get, post};
use axum::Router;

use reverse_proxy::config::dynamic_config::{
    BodyConfig, DynamicConfig, RateLimitConfig, SiteConfig,
};
use reverse_proxy::proxy::body_limit::DEFAULT_BODY_LIMIT_BYTES;
use reverse_proxy::proxy::router_with_body_limit;
use tower::ServiceExt;

#[tokio::test]
async fn test_upstream_spawn_and_connect() {
    let upstream = helpers::http_test_helper::TestUpstream::spawn_ok().await;
    let client = reqwest::Client::new();
    let resp = client
        .get(format!("http://127.0.0.1:{}/", upstream.addr.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let _ = upstream.shutdown_tx.send(());
}

#[test]
fn test_self_signed_cert_generation() {
    let cert = helpers::tls_test_helper::generate_self_signed_cert(&["test.local"]);
    assert!(!cert.cert_pem.is_empty());
    assert!(!cert.key_pem.is_empty());
    assert!(cert.cert_pem.contains("BEGIN CERTIFICATE"));
    assert!(cert.key_pem.contains("BEGIN"));
}

#[test]
fn test_config_fixtures() {
    let static_config = reverse_proxy::config::test_fixtures::test_static_config();
    assert!(!static_config.listeners.is_empty());

    let dynamic_config = reverse_proxy::config::test_fixtures::test_dynamic_config();
    assert!(!dynamic_config.sites.is_empty());
}

#[tokio::test]
async fn test_health_check_local_port_returns_200() {
    let (addr, handle) = reverse_proxy::health::start_health_check_listener(0, None, None)
        .await
        .unwrap();

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("http://127.0.0.1:{}/health", addr.port()))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body = resp.text().await.unwrap();
    assert!(body.is_empty());

    handle.abort();
}

#[tokio::test]
async fn test_health_check_local_port_binds_localhost() {
    let (addr, handle) = reverse_proxy::health::start_health_check_listener(0, None, None)
        .await
        .unwrap();

    assert!(addr.ip().is_loopback());
    assert_eq!(addr.ip().to_string(), "127.0.0.1");

    handle.abort();
}

#[tokio::test]
async fn test_health_check_binds_random_port_when_zero() {
    let result = reverse_proxy::health::start_health_check_listener(0, None, None).await;
    assert!(result.is_ok());
    let (addr, handle) = result.unwrap();
    assert_ne!(addr.port(), 0);
    handle.abort();
}

fn make_rate_limit_app(
    limiter: Arc<reverse_proxy::rate_limit::RateLimiter>,
) -> axum::extract::connect_info::IntoMakeServiceWithConnectInfo<Router, std::net::SocketAddr> {
    Router::new()
        .route("/", get(|| async { "ok" }))
        .layer(axum::middleware::from_fn_with_state(
            limiter,
            reverse_proxy::rate_limit::rate_limit_middleware,
        ))
        .into_make_service_with_connect_info::<std::net::SocketAddr>()
}

#[tokio::test]
async fn test_rate_limit_allows_within_burst() {
    let mut config = reverse_proxy::config::test_fixtures::test_dynamic_config();
    config.rate_limit = reverse_proxy::config::RateLimitConfig {
        requests_per_second: 10,
        burst: 5,
    };
    let config_arc = Arc::new(ArcSwap::from_pointee(config));
    let limiter = Arc::new(reverse_proxy::rate_limit::RateLimiter::new(config_arc));

    let app = make_rate_limit_app(limiter);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async { axum::serve(listener, app).await.unwrap() });

    let client = reqwest::Client::new();
    for _ in 0..5 {
        let resp = client
            .get(format!("http://127.0.0.1:{}/", addr.port()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
    }
}

#[tokio::test]
async fn test_rate_limit_rejects_above_burst() {
    let mut config = reverse_proxy::config::test_fixtures::test_dynamic_config();
    config.rate_limit = reverse_proxy::config::RateLimitConfig {
        requests_per_second: 10,
        burst: 2,
    };
    let config_arc = Arc::new(ArcSwap::from_pointee(config));
    let limiter = Arc::new(reverse_proxy::rate_limit::RateLimiter::new(config_arc));

    let app = make_rate_limit_app(limiter);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async { axum::serve(listener, app).await.unwrap() });

    let client = reqwest::Client::new();
    for _ in 0..2 {
        let resp = client
            .get(format!("http://127.0.0.1:{}/", addr.port()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
    }

    let resp = client
        .get(format!("http://127.0.0.1:{}/", addr.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    let body = resp.text().await.unwrap();
    assert_eq!(body, "Too Many Requests");
}

#[tokio::test]
async fn test_rate_limit_429_response_body() {
    let mut config = reverse_proxy::config::test_fixtures::test_dynamic_config();
    config.rate_limit = reverse_proxy::config::RateLimitConfig {
        requests_per_second: 10,
        burst: 1,
    };
    let config_arc = Arc::new(ArcSwap::from_pointee(config));
    let limiter = Arc::new(reverse_proxy::rate_limit::RateLimiter::new(config_arc));

    let app = make_rate_limit_app(limiter);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async { axum::serve(listener, app).await.unwrap() });

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("http://127.0.0.1:{}/", addr.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    let resp = client
        .get(format!("http://127.0.0.1:{}/", addr.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    let body = resp.text().await.unwrap();
    assert_eq!(body, "Too Many Requests");
}

#[tokio::test]
async fn test_rate_limit_per_ip_independent() {
    let mut config = reverse_proxy::config::test_fixtures::test_dynamic_config();
    config.rate_limit = reverse_proxy::config::RateLimitConfig {
        requests_per_second: 10,
        burst: 1,
    };
    let config_arc = Arc::new(ArcSwap::from_pointee(config));
    let limiter = Arc::new(reverse_proxy::rate_limit::RateLimiter::new(config_arc));

    let app = make_rate_limit_app(limiter);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async { axum::serve(listener, app).await.unwrap() });

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("http://127.0.0.1:{}/", addr.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    let resp2 = client
        .get(format!("http://127.0.0.1:{}/", addr.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn test_rate_limit_without_connect_info_rejected_with_429() {
    let mut config = reverse_proxy::config::test_fixtures::test_dynamic_config();
    config.rate_limit = reverse_proxy::config::RateLimitConfig {
        requests_per_second: 10,
        burst: 20,
    };
    let config_arc = Arc::new(ArcSwap::from_pointee(config));
    let limiter = Arc::new(reverse_proxy::rate_limit::RateLimiter::new(config_arc));

    let app = Router::new().route("/", get(|| async { "ok" })).layer(
        axum::middleware::from_fn_with_state(
            limiter,
            reverse_proxy::rate_limit::rate_limit_middleware,
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async { axum::serve(listener, app).await.unwrap() });

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("http://127.0.0.1:{}/", addr.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    let body = resp.text().await.unwrap();
    assert_eq!(body, "Too Many Requests");
}

#[tokio::test]
async fn test_rate_limit_xff_header_ignored_same_bucket() {
    let mut config = reverse_proxy::config::test_fixtures::test_dynamic_config();
    config.rate_limit = reverse_proxy::config::RateLimitConfig {
        requests_per_second: 10,
        burst: 2,
    };
    let config_arc = Arc::new(ArcSwap::from_pointee(config));
    let limiter = Arc::new(reverse_proxy::rate_limit::RateLimiter::new(config_arc));

    let app = make_rate_limit_app(limiter);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async { axum::serve(listener, app).await.unwrap() });

    let client = reqwest::Client::new();

    let resp = client
        .get(format!("http://127.0.0.1:{}/", addr.port()))
        .header("X-Forwarded-For", "10.0.0.1")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    let resp = client
        .get(format!("http://127.0.0.1:{}/", addr.port()))
        .header("X-Forwarded-For", "10.0.0.2")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    let resp = client
        .get(format!("http://127.0.0.1:{}/", addr.port()))
        .header("X-Forwarded-For", "10.0.0.3")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn test_rate_limit_eviction_task() {
    let mut config = reverse_proxy::config::test_fixtures::test_dynamic_config();
    config.rate_limit = reverse_proxy::config::RateLimitConfig {
        requests_per_second: 10,
        burst: 20,
    };
    let config_arc = Arc::new(ArcSwap::from_pointee(config));
    let limiter = Arc::new(reverse_proxy::rate_limit::RateLimiter::new(config_arc));

    limiter.check_and_consume(std::net::IpAddr::from([192, 168, 1, 1]));

    let shutdown = Arc::new(reverse_proxy::shutdown::GracefulShutdown::new(30));
    let handle = reverse_proxy::rate_limit::start_eviction_task(
        limiter.clone(),
        Duration::from_millis(50),
        Duration::from_millis(100),
        shutdown.subscribe(),
    );

    tokio::time::sleep(Duration::from_millis(200)).await;

    assert!(!limiter.contains_ip(std::net::IpAddr::from([192, 168, 1, 1])));

    handle.abort();
}

fn make_redirect_listener_config(
    bind_addr: &str,
    http_port: u16,
    https_port: u16,
) -> reverse_proxy::config::static_config::ListenerConfig {
    reverse_proxy::config::static_config::ListenerConfig {
        bind_addr: bind_addr.to_string(),
        http_port,
        https_port,
        tls: reverse_proxy::config::static_config::TlsConfig {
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
    }
}

#[tokio::test]
async fn test_http_redirect_returns_301_with_location() {
    let config = make_redirect_listener_config("127.0.0.1", 0, 443);
    let (addr, handle) = reverse_proxy::tls::redirect::start_http_redirect_listener(&config)
        .await
        .unwrap();

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let resp = client
        .get(format!("http://127.0.0.1:{}/some/path", addr.port()))
        .header("Host", "example.com")
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), reqwest::StatusCode::MOVED_PERMANENTLY);
    let location = resp.headers().get("location").unwrap().to_str().unwrap();
    assert_eq!(location, "https://example.com/some/path");

    handle.abort();
}

#[tokio::test]
async fn test_http_redirect_port_443_omitted_from_url() {
    let config = make_redirect_listener_config("127.0.0.1", 0, 443);
    let (addr, handle) = reverse_proxy::tls::redirect::start_http_redirect_listener(&config)
        .await
        .unwrap();

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let resp = client
        .get(format!("http://127.0.0.1:{}/", addr.port()))
        .header("Host", "example.com")
        .send()
        .await
        .unwrap();

    let location = resp.headers().get("location").unwrap().to_str().unwrap();
    assert_eq!(location, "https://example.com/");

    handle.abort();
}

#[tokio::test]
async fn test_http_redirect_non_443_port_included_in_url() {
    let config = make_redirect_listener_config("127.0.0.1", 0, 8443);
    let (addr, handle) = reverse_proxy::tls::redirect::start_http_redirect_listener(&config)
        .await
        .unwrap();

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let resp = client
        .get(format!("http://127.0.0.1:{}/", addr.port()))
        .header("Host", "example.com")
        .send()
        .await
        .unwrap();

    let location = resp.headers().get("location").unwrap().to_str().unwrap();
    assert_eq!(location, "https://example.com:8443/");

    handle.abort();
}

#[tokio::test]
async fn test_http_redirect_empty_host_returns_400() {
    let config = make_redirect_listener_config("127.0.0.1", 0, 443);
    let (addr, handle) = reverse_proxy::tls::redirect::start_http_redirect_listener(&config)
        .await
        .unwrap();

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: \r\nConnection: close\r\n\r\n")
        .await
        .unwrap();

    let mut response = vec![0u8; 4096];
    let n = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        stream.read(&mut response),
    )
    .await
    .unwrap()
    .unwrap();
    let response_str = String::from_utf8_lossy(&response[..n]);
    assert!(
        response_str.contains(" 400 "),
        "expected 400 status, got: {response_str}"
    );

    handle.abort();
}

#[tokio::test]
async fn test_http_redirect_no_host_header_returns_400() {
    let config = make_redirect_listener_config("127.0.0.1", 0, 443);
    let (addr, handle) = reverse_proxy::tls::redirect::start_http_redirect_listener(&config)
        .await
        .unwrap();

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET / HTTP/1.0\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();

    let mut response = vec![0u8; 4096];
    let n = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        stream.read(&mut response),
    )
    .await
    .unwrap()
    .unwrap();
    let response_str = String::from_utf8_lossy(&response[..n]);
    assert!(
        response_str.contains(" 400 "),
        "expected 400 status, got: {response_str}"
    );

    handle.abort();
}

#[tokio::test]
async fn test_http_redirect_strips_host_port() {
    let config = make_redirect_listener_config("127.0.0.1", 0, 443);
    let (addr, handle) = reverse_proxy::tls::redirect::start_http_redirect_listener(&config)
        .await
        .unwrap();

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let resp = client
        .get(format!("http://127.0.0.1:{}/path", addr.port()))
        .header("Host", "example.com:8080")
        .send()
        .await
        .unwrap();

    let location = resp.headers().get("location").unwrap().to_str().unwrap();
    assert_eq!(location, "https://example.com/path");

    handle.abort();
}

#[tokio::test]
async fn test_http_redirect_preserves_query_string() {
    let config = make_redirect_listener_config("127.0.0.1", 0, 443);
    let (addr, handle) = reverse_proxy::tls::redirect::start_http_redirect_listener(&config)
        .await
        .unwrap();

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let resp = client
        .get(format!(
            "http://127.0.0.1:{}/search?q=test&page=1",
            addr.port()
        ))
        .header("Host", "git.alk.dev")
        .send()
        .await
        .unwrap();

    let location = resp.headers().get("location").unwrap().to_str().unwrap();
    assert_eq!(location, "https://git.alk.dev/search?q=test&page=1");

    handle.abort();
}

#[tokio::test]
async fn test_http_redirect_acme_challenge_returns_404() {
    let config = make_redirect_listener_config("127.0.0.1", 0, 443);
    let (addr, handle) = reverse_proxy::tls::redirect::start_http_redirect_listener(&config)
        .await
        .unwrap();

    let client = reqwest::Client::new();
    let resp = client
        .get(format!(
            "http://127.0.0.1:{}/.well-known/acme-challenge/abc123",
            addr.port()
        ))
        .header("Host", "example.com")
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    handle.abort();
}

async fn spawn_echoing_upstream() -> helpers::http_test_helper::TestUpstream {
    helpers::http_test_helper::TestUpstream::spawn(|| {
        Router::new().route(
            "/",
            get(|req: axum::extract::Request| async move {
                let host = req
                    .headers()
                    .get("host")
                    .map(|v| v.to_str().unwrap().to_string())
                    .unwrap_or_default();
                let proto = req
                    .headers()
                    .get("x-forwarded-proto")
                    .map(|v| v.to_str().unwrap().to_string())
                    .unwrap_or_default();
                format!("host={}|proto={}", host, proto)
            }),
        )
    })
    .await
}

async fn spawn_upgrade_echoing_upstream() -> helpers::http_test_helper::TestUpstream {
    helpers::http_test_helper::TestUpstream::spawn(|| {
        Router::new().route(
            "/ws-probe",
            get(|req: axum::extract::Request| async move {
                let connection = req.headers().get("connection").is_some();
                let upgrade = req.headers().get("upgrade").is_some();
                format!("connection={}|upgrade={}", connection, upgrade)
            }),
        )
    })
    .await
}

async fn start_ws_probe_proxy(sites: Vec<SiteConfig>) -> axum::Router {
    let config = DynamicConfig::from_sites(
        sites,
        RateLimitConfig {
            requests_per_second: 100,
            burst: 100,
        },
        BodyConfig {
            limit_bytes: 104857600,
        },
    );
    let config_arc = Arc::new(ArcSwap::from_pointee(config));
    let proxy_state = Arc::new(reverse_proxy::proxy::ProxyState {
        config: config_arc.clone(),
        http_client: reverse_proxy::proxy::create_http_client(),
        https_client: reverse_proxy::proxy::create_https_client(
            reverse_proxy::proxy::create_client_tls_config().expect("client TLS config"),
        )
        .expect("https client"),
        client_tls_config: reverse_proxy::proxy::create_client_tls_config().expect("client TLS config"),
        ws_refusal_coalescer: reverse_proxy::proxy::RefusalWarnCoalescer::default(),
    });
    let rate_limiter = Arc::new(reverse_proxy::rate_limit::RateLimiter::new(config_arc.clone()));
    reverse_proxy::proxy::build_router(proxy_state, config_arc, rate_limiter)
}

fn ws_probe_request(path: &str, upgrade_headers: bool) -> axum::http::Request<axum::body::Body> {
    use axum::http::Request;
    let mut builder = Request::builder()
        .method("GET")
        .uri(path)
        .header("host", "test.local");
    if upgrade_headers {
        builder = builder
            .header("connection", "upgrade")
            .header("upgrade", "websocket");
    }
    let mut req = builder.body(axum::body::Body::empty()).unwrap();
    req.extensions_mut().insert(axum::extract::ConnectInfo(
        std::net::SocketAddr::from(([127, 0, 0, 1], 54323)),
    ));
    req
}

#[tokio::test]
async fn test_proxy_strips_upgrade_headers_when_websockets_disabled() {
    let upstream = spawn_upgrade_echoing_upstream().await;
    let addr = format!("127.0.0.1:{}", upstream.addr.port());
    let router = start_ws_probe_proxy(vec![make_site_config(&addr)]).await;

    let resp = router.oneshot(ws_probe_request("/ws-probe", true)).await.unwrap();
    assert!(resp.status() == axum::http::StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert_eq!(body, "connection=false|upgrade=false");

    let _ = upstream.shutdown_tx.send(());
}

#[tokio::test]
async fn test_proxy_claims_upgrade_when_websockets_enabled_and_forwards_non_101_with_upgrade_headers() {
    let upstream = spawn_upgrade_echoing_upstream().await;
    let addr = format!("127.0.0.1:{}", upstream.addr.port());
    let site = SiteConfig {
        enable_websockets: true,
        ..make_site_config(&addr)
    };
    let router = start_ws_probe_proxy(vec![site]).await;

    let resp = router.oneshot(ws_probe_request("/ws-probe", true)).await.unwrap();
    assert!(resp.status() == axum::http::StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert_eq!(body, "connection=true|upgrade=true");

    let _ = upstream.shutdown_tx.send(());
}

fn make_site_config(upstream_addr: &str) -> SiteConfig {
    SiteConfig {
        host: "test.local".to_string(),
        upstream: upstream_addr.to_string(),
        ..SiteConfig::default()
    }
}

fn make_dynamic_config_with_site(upstream_addr: &str) -> DynamicConfig {
    DynamicConfig::from_sites(
        vec![make_site_config(upstream_addr)],
        RateLimitConfig {
            requests_per_second: 100,
            burst: 100,
        },
        BodyConfig {
            limit_bytes: 104857600,
        },
    )
}

fn make_https_test_proxy_state(upstream_addr: &str) -> Arc<reverse_proxy::proxy::ProxyState> {
    Arc::new(reverse_proxy::proxy::ProxyState {
        config: Arc::new(ArcSwap::from_pointee(make_dynamic_config_with_site(
            upstream_addr,
        ))),
        http_client: reverse_proxy::proxy::create_http_client(),
        https_client: reverse_proxy::proxy::create_https_client(
            reverse_proxy::proxy::create_client_tls_config().expect("client TLS config"),
        )
        .expect("https client"),
        client_tls_config: reverse_proxy::proxy::create_client_tls_config().expect("client TLS config"),
        ws_refusal_coalescer: reverse_proxy::proxy::RefusalWarnCoalescer::default(),
    })
}

// Regression test: Gitea's self-check reported "Current URL doesn't match the
// URL seen by Gitea" because HTTP/2 requests carried the upstream authority
// (127.0.0.1:3000) as the Host header instead of the client's :authority
// (test.local). HTTP/2 requests have no literal Host header, so the proxy
// must reconstruct it from the request URI's authority. Without the fix, the
// hyper-util client (set_host=true) inserts the upstream authority.
#[tokio::test]
async fn test_proxy_forwards_client_authority_as_host() {
    let upstream = spawn_echoing_upstream().await;
    let upstream_addr = format!("127.0.0.1:{}", upstream.addr.port());
    let proxy_state = make_https_test_proxy_state(&upstream_addr);
    let config_arc = Arc::new(ArcSwap::from_pointee(make_dynamic_config_with_site(
        &upstream_addr,
    )));
    let rate_limiter =
        Arc::new(reverse_proxy::rate_limit::RateLimiter::new(config_arc.clone()));
    let router = reverse_proxy::proxy::build_router(proxy_state, config_arc, rate_limiter);

    // Simulates an HTTP/2 request translated by hyper: the :authority
    // pseudo-header becomes the URI authority and no Host header is present.
    let mut req = axum::http::Request::builder()
        .method("GET")
        .uri("http://test.local/")
        .header("x-forwarded-proto", "https")
        .body(axum::body::Body::empty())
        .unwrap();
    req.extensions_mut().insert(axum::extract::ConnectInfo(
        std::net::SocketAddr::from(([127, 0, 0, 1], 54321)),
    ));
    let resp = router.oneshot(req).await.unwrap();
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert_eq!(body, "host=test.local|proto=https");

    let _ = upstream.shutdown_tx.send(());
}

// HTTP/1.1 requests carry a real Host header and an origin-form request
// target — the Host header must be routed on and forwarded unchanged.
#[tokio::test]
async fn test_proxy_preserves_client_host_header_for_http1() {
    let upstream = spawn_echoing_upstream().await;
    let upstream_addr = format!("127.0.0.1:{}", upstream.addr.port());
    let proxy_state = make_https_test_proxy_state(&upstream_addr);
    let config_arc = Arc::new(ArcSwap::from_pointee(make_dynamic_config_with_site(
        &upstream_addr,
    )));
    let rate_limiter =
        Arc::new(reverse_proxy::rate_limit::RateLimiter::new(config_arc.clone()));
    let router = reverse_proxy::proxy::build_router(proxy_state, config_arc, rate_limiter);

    let mut req = axum::http::Request::builder()
        .method("GET")
        .uri("/")
        .header("host", "test.local")
        .header("x-forwarded-proto", "https")
        .body(axum::body::Body::empty())
        .unwrap();
    req.extensions_mut().insert(axum::extract::ConnectInfo(
        std::net::SocketAddr::from(([127, 0, 0, 1], 54322)),
    ));
    let resp = router.oneshot(req).await.unwrap();
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert_eq!(body, "host=test.local|proto=https");

    let _ = upstream.shutdown_tx.send(());
}

fn write_valid_config(dir: &Path) -> std::path::PathBuf {
    let config_path = dir.join("config.toml");
    let config = r#"
health_check_port = 9900
admin_key_path = "/etc/reverse-proxy/admin-key"

[logging]
level = "info"
format = "text"

[[listeners]]
bind_addr = "127.0.0.1"
https_port = 443

[listeners.tls]
mode = "acme"
acme_domains = ["test.local"]
acme_cache_dir = "/tmp/acme-cache"
acme_contact = "mailto:admin@test.local"

[[listeners.sites]]
host = "test.local"
upstream = "127.0.0.1:8080"

[rate_limit]
requests_per_second = 10
burst = 20

[body]
limit_bytes = 104857600
"#;
    std::fs::write(&config_path, config).unwrap();
    config_path
}

fn write_invalid_config(dir: &Path) -> std::path::PathBuf {
    let config_path = dir.join("config.toml");
    let config = r#"
health_check_port = 9900
"#;
    std::fs::write(&config_path, config).unwrap();
    config_path
}

fn binary_path() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_BIN_EXE_reverse-proxy"))
}

#[test]
fn test_validate_valid_config_exits_0() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = write_valid_config(dir.path());
    let output = Command::new(binary_path())
        .arg("--config")
        .arg(config_path.to_str().unwrap())
        .arg("--validate")
        .output()
        .expect("failed to run binary");
    assert_eq!(
        output.status.code(),
        Some(0),
        "expected exit 0 with valid config, got {}: stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn test_validate_invalid_config_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = write_invalid_config(dir.path());
    let output = Command::new(binary_path())
        .arg("--config")
        .arg(config_path.to_str().unwrap())
        .arg("--validate")
        .output()
        .expect("failed to run binary");
    assert!(
        output.status.code() == Some(1) || output.status.code() == Some(2),
        "expected non-zero exit with invalid config, got {}: stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn test_validate_missing_config_file_exits_1() {
    let output = Command::new(binary_path())
        .arg("--config")
        .arg("/nonexistent/path/config.toml")
        .arg("--validate")
        .output()
        .expect("failed to run binary");
    assert_ne!(
        output.status.code(),
        Some(0),
        "expected non-zero exit for missing config"
    );
}

#[test]
fn test_validate_wildcard_bind_via_cli_flag() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = write_valid_config(dir.path());
    let output = Command::new(binary_path())
        .arg("--config")
        .arg(config_path.to_str().unwrap())
        .arg("--validate")
        .arg("--allow-wildcard-bind")
        .output()
        .expect("failed to run binary");
    assert_eq!(
        output.status.code(),
        Some(0),
        "expected exit 0 with --allow-wildcard-bind, got {}: stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn test_dynamic_config_with_limit(limit_bytes: u64) -> Arc<ArcSwap<DynamicConfig>> {
    let sites = vec![SiteConfig {
        host: "test.local".to_string(),
        upstream: "127.0.0.1:8080".to_string(),
        ..Default::default()
    }];
    let config = DynamicConfig::from_sites(
        sites,
        RateLimitConfig {
            requests_per_second: 10,
            burst: 20,
        },
        BodyConfig { limit_bytes },
    );
    Arc::new(ArcSwap::from_pointee(config))
}

async fn spawn_server_with_limit(limit_bytes: u64) -> helpers::http_test_helper::TestUpstream {
    let config = test_dynamic_config_with_limit(limit_bytes);
    helpers::http_test_helper::TestUpstream::spawn(|| {
        let app = Router::new().route(
            "/",
            post(|body: axum::body::Body| async move {
                let _ = body;
                "ok"
            }),
        );
        router_with_body_limit(app, config.clone())
    })
    .await
}

#[tokio::test]
async fn test_body_limit_rejects_oversized_request() {
    let server = spawn_server_with_limit(100).await;
    let client = reqwest::Client::new();

    let large_body = vec![0u8; 200];
    let resp = client
        .post(format!("http://127.0.0.1:{}/", server.addr.port()))
        .body(large_body)
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);
    let body = resp.text().await.unwrap();
    assert_eq!(body, "Payload Too Large");

    let _ = server.shutdown_tx.send(());
}

#[tokio::test]
async fn test_body_limit_allows_request_within_limit() {
    let server = spawn_server_with_limit(100).await;
    let client = reqwest::Client::new();

    let small_body = vec![0u8; 50];
    let resp = client
        .post(format!("http://127.0.0.1:{}/", server.addr.port()))
        .body(small_body)
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    let _ = server.shutdown_tx.send(());
}

#[tokio::test]
async fn test_body_limit_allows_request_at_exact_limit() {
    let server = spawn_server_with_limit(100).await;
    let client = reqwest::Client::new();

    let exact_body = vec![0u8; 100];
    let resp = client
        .post(format!("http://127.0.0.1:{}/", server.addr.port()))
        .body(exact_body)
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    let _ = server.shutdown_tx.send(());
}

#[tokio::test]
async fn test_body_limit_content_length_header_rejection() {
    let server = spawn_server_with_limit(100).await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("http://127.0.0.1:{}/", server.addr.port()))
        .header("content-length", "200")
        .body(vec![0u8; 200])
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);
    let body = resp.text().await.unwrap();
    assert_eq!(body, "Payload Too Large");

    let _ = server.shutdown_tx.send(());
}

#[tokio::test]
async fn test_body_limit_default_is_100mb() {
    assert_eq!(DEFAULT_BODY_LIMIT_BYTES, 104_857_600);
}

#[tokio::test]
async fn test_body_limit_empty_body_request_succeeds() {
    let server = spawn_server_with_limit(100).await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("http://127.0.0.1:{}/", server.addr.port()))
        .body("")
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    let _ = server.shutdown_tx.send(());
}

#[tokio::test]
async fn test_graceful_shutdown_trigger() {
    let shutdown = Arc::new(reverse_proxy::shutdown::GracefulShutdown::new(30));

    assert!(!shutdown.is_shutdown_requested());

    let mut rx = shutdown.subscribe();
    assert!(!*rx.borrow_and_update());

    shutdown.trigger_shutdown();

    assert!(shutdown.is_shutdown_requested());
    assert!(rx.has_changed().unwrap());
    assert!(*rx.borrow_and_update());
}

#[tokio::test]
async fn test_graceful_shutdown_custom_timeout() {
    let shutdown = reverse_proxy::shutdown::GracefulShutdown::new(60);
    assert_eq!(shutdown.shutdown_timeout(), Duration::from_secs(60));
}

#[tokio::test]
async fn test_graceful_shutdown_subscribe_multiple_receivers() {
    let shutdown = Arc::new(reverse_proxy::shutdown::GracefulShutdown::new(10));

    let mut rx1 = shutdown.subscribe();
    let mut rx2 = shutdown.subscribe();

    assert!(!*rx1.borrow_and_update());
    assert!(!*rx2.borrow_and_update());

    shutdown.trigger_shutdown();

    assert!(rx1.has_changed().unwrap());
    assert!(rx2.has_changed().unwrap());
}

#[tokio::test]
async fn test_sighup_config_reload_valid_config() {
    let config_arc = Arc::new(ArcSwap::from_pointee(
        reverse_proxy::config::test_fixtures::test_dynamic_config(),
    ));
    let static_config = reverse_proxy::config::test_fixtures::test_static_config();
    let reload_handle = Arc::new(reverse_proxy::config::ConfigReloadHandle::new(
        config_arc.clone(),
        static_config,
        false,
    ));

    let dir = tempfile::tempdir().unwrap();
    let config_content = r#"
health_check_port = 9900
admin_key_path = "/tmp/test-admin-key"

[logging]
level = "info"
format = "text"

[rate_limit]
requests_per_second = 20
burst = 40

[body]
limit_bytes = 104857600

[[listeners]]
bind_addr = "127.0.0.1"
http_port = 80
https_port = 443

[listeners.tls]
mode = "acme"
acme_domains = ["test.local"]
acme_cache_dir = "/tmp/acme-cache"
acme_directory = "staging"
acme_contact = "mailto:admin@test.local"

[[listeners.sites]]
host = "test.local"
upstream = "127.0.0.1:8080"
"#;
    let config_path = dir.path().join("config.toml");
    tokio::fs::write(&config_path, config_content)
        .await
        .unwrap();

    let config_path_str = config_path.to_str().unwrap().to_string();
    reverse_proxy::shutdown::handle_sighup_reload(&reload_handle, &config_path_str).await;

    let loaded = reload_handle.load();
    assert_eq!(loaded.rate_limit.requests_per_second, 20);
    assert_eq!(loaded.rate_limit.burst, 40);
}

#[tokio::test]
async fn test_sighup_config_reload_invalid_config_keeps_old() {
    let config_arc = Arc::new(ArcSwap::from_pointee(
        reverse_proxy::config::test_fixtures::test_dynamic_config(),
    ));
    let static_config = reverse_proxy::config::test_fixtures::test_static_config();
    let reload_handle = Arc::new(reverse_proxy::config::ConfigReloadHandle::new(
        config_arc.clone(),
        static_config,
        false,
    ));

    let dir = tempfile::tempdir().unwrap();
    let config_content = "invalid toml {{{";
    let config_path = dir.path().join("config.toml");
    tokio::fs::write(&config_path, config_content)
        .await
        .unwrap();

    let config_path_str = config_path.to_str().unwrap().to_string();
    let _ = reverse_proxy::shutdown::handle_sighup_reload(&reload_handle, &config_path_str).await;

    let loaded = reload_handle.load();
    assert_eq!(loaded.rate_limit.requests_per_second, 10);
}

#[tokio::test]
async fn test_graceful_shutdown_with_health_check() {
    let (addr, handle) = reverse_proxy::health::start_health_check_listener(0, None, None)
        .await
        .unwrap();

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("http://127.0.0.1:{}/health", addr.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    let shutdown = Arc::new(reverse_proxy::shutdown::GracefulShutdown::new(5));
    let rx = shutdown.subscribe();

    assert!(!shutdown.is_shutdown_requested());

    shutdown.trigger_shutdown();
    assert!(shutdown.is_shutdown_requested());
    assert!(rx.has_changed().unwrap());

    handle.abort();
}

mod idle_timeout_tests {
    use super::*;
    use crate::helpers::tls_harness::{connect_tls, make_test_tls_acceptor};
    use reverse_proxy::server::InFlightCounter;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn make_proxy_router_with_upstream(
        upstream: String,
    ) -> (
        Arc<reverse_proxy::proxy::ProxyState>,
        Arc<ArcSwap<DynamicConfig>>,
        Arc<reverse_proxy::rate_limit::RateLimiter>,
    ) {
        let sites = vec![SiteConfig {
            host: "test.local".to_string(),
            upstream,
            ..Default::default()
        }];
        let config = DynamicConfig::from_sites(
            sites,
            RateLimitConfig {
                requests_per_second: 100,
                burst: 100,
            },
            BodyConfig {
                limit_bytes: 104857600,
            },
        );
        let config_arc = Arc::new(ArcSwap::from_pointee(config));
        let proxy_state = Arc::new(reverse_proxy::proxy::ProxyState {
            config: config_arc.clone(),
            http_client: reverse_proxy::proxy::create_http_client(),
            https_client: reverse_proxy::proxy::create_https_client(
                reverse_proxy::proxy::create_client_tls_config().expect("client TLS config"),
            )
            .expect("https client"),
            client_tls_config: reverse_proxy::proxy::create_client_tls_config().expect("client TLS config"),
            ws_refusal_coalescer: reverse_proxy::proxy::RefusalWarnCoalescer::default(),
        });
        let rate_limiter =
            Arc::new(reverse_proxy::rate_limit::RateLimiter::new(config_arc.clone()));
        (proxy_state, config_arc, rate_limiter)
    }

    async fn start_test_https_server_with_upstream(
        idle_timeout: Duration,
        upstream: String,
    ) -> (
        std::net::SocketAddr,
        Arc<InFlightCounter>,
        tokio::task::JoinHandle<()>,
        tokio::sync::watch::Sender<bool>,
    ) {
        start_test_https_server_with_timeouts(idle_timeout, Duration::from_secs(10), upstream).await
    }

    async fn start_test_https_server_with_timeouts(
        idle_timeout: Duration,
        handshake_timeout: Duration,
        upstream: String,
    ) -> (
        std::net::SocketAddr,
        Arc<InFlightCounter>,
        tokio::task::JoinHandle<()>,
        tokio::sync::watch::Sender<bool>,
    ) {
        let conn_sem = reverse_proxy::server::ConnectionSemaphore::new(1024);
        spawn_test_https_server(idle_timeout, handshake_timeout, upstream, conn_sem).await
    }

    async fn spawn_test_https_server(
        idle_timeout: Duration,
        handshake_timeout: Duration,
        upstream: String,
        conn_sem: Arc<reverse_proxy::server::ConnectionSemaphore>,
    ) -> (
        std::net::SocketAddr,
        Arc<InFlightCounter>,
        tokio::task::JoinHandle<()>,
        tokio::sync::watch::Sender<bool>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let tls_acceptor = make_test_tls_acceptor();
        let (proxy_state, config_arc, rate_limiter) = make_proxy_router_with_upstream(upstream);
        let router = reverse_proxy::proxy::build_router(proxy_state, config_arc, rate_limiter);
        let in_flight = InFlightCounter::new();
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

        let in_flight_clone = in_flight.clone();
        let handle = tokio::spawn(async move {
            reverse_proxy::server::serve_https_listener(
                listener,
                tls_acceptor,
                router,
                shutdown_rx,
                in_flight_clone,
                idle_timeout,
                handshake_timeout,
                conn_sem,
            )
            .await;
        });

        (addr, in_flight, handle, shutdown_tx)
    }

    #[tokio::test]
    async fn idle_http1_connection_closed_after_timeout() {
        let idle_timeout = Duration::from_millis(500);
        let upstream = helpers::http_test_helper::TestUpstream::spawn_ok().await;
        let upstream_addr = format!("127.0.0.1:{}", upstream.addr.port());
        let (addr, in_flight, _handle, _shutdown_tx) =
            start_test_https_server_with_upstream(idle_timeout, upstream_addr).await;

        let mut tls_stream = connect_tls(addr).await;

        tls_stream
            .write_all(b"GET / HTTP/1.1\r\nHost: test.local\r\nConnection: keep-alive\r\n\r\n")
            .await
            .unwrap();

        let mut buf = vec![0u8; 4096];
        let n = tokio::time::timeout(Duration::from_secs(2), tls_stream.read(&mut buf))
            .await
            .expect("timeout waiting for first response")
            .expect("read error");
        let response = String::from_utf8_lossy(&buf[..n]);
        assert!(
            response.starts_with("HTTP/1.1 200 OK"),
            "expected a real 200 round-trip from the upstream, got: {response}"
        );

        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            in_flight.count(),
            1,
            "connection should still be in-flight right after response"
        );

        let read_result = tokio::time::timeout(
            idle_timeout + Duration::from_secs(2),
            tls_stream.read(&mut buf),
        )
        .await
        .expect("timeout waiting for idle close");

        let closed = match read_result {
            Ok(0) => true,
            Ok(_) => false,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => true,
            Err(e) => panic!("unexpected read error: {e:?}"),
        };
        assert!(
            closed,
            "connection should be closed by server after idle timeout"
        );

        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            in_flight.count(),
            0,
            "in-flight count should be 0 after connection closed"
        );

        let _ = upstream.shutdown_tx.send(());
    }

    #[tokio::test]
    async fn active_http1_connection_not_closed_within_timeout() {
        let idle_timeout = Duration::from_secs(2);
        let upstream = helpers::http_test_helper::TestUpstream::spawn_ok().await;
        let upstream_addr = format!("127.0.0.1:{}", upstream.addr.port());
        let (addr, in_flight, _handle, _shutdown_tx) =
            start_test_https_server_with_upstream(idle_timeout, upstream_addr).await;

        let mut tls_stream = connect_tls(addr).await;

        tls_stream
            .write_all(b"GET / HTTP/1.1\r\nHost: test.local\r\nConnection: keep-alive\r\n\r\n")
            .await
            .unwrap();

        let mut buf = vec![0u8; 4096];
        let n = tokio::time::timeout(Duration::from_secs(2), tls_stream.read(&mut buf))
            .await
            .expect("timeout waiting for first response")
            .expect("read error");
        let response = String::from_utf8_lossy(&buf[..n]);
        assert!(
            response.starts_with("HTTP/1.1 200 OK"),
            "expected a real 200 round-trip from the upstream, got: {response}"
        );

        let read_result = tokio::time::timeout(
            idle_timeout / 2,
            tls_stream.read(&mut buf),
        )
        .await;

        assert!(
            read_result.is_err(),
            "connection should NOT be closed within idle timeout"
        );

        assert_eq!(
            in_flight.count(),
            1,
            "connection should still be in-flight (active)"
        );

        let _ = upstream.shutdown_tx.send(());
    }

    // Reproducer for review #009 C2: a streaming response body that outlasts
    // the idle timeout must NOT be killed mid-stream by the watchdog. The
    // watchdog should only fire when no request is in flight AND no response
    // body is still streaming. With the current code (commit 4ab8c51),
    // `in_flight` is decremented when the handler returns the Response, not
    // when the body finishes streaming, so this test is expected to FAIL.
    #[tokio::test]
    async fn streaming_body_not_killed_by_idle_watchdog() {
        // Stream one chunk every 200ms for 3s total (15 chunks). The stream
        // outlasts the 500ms idle timeout by 6x.
        let chunk_interval = Duration::from_millis(200);
        let num_chunks: usize = 15;
        let idle_timeout = Duration::from_millis(500);

        let upstream =
            helpers::http_test_helper::TestUpstream::spawn_slow_stream(chunk_interval, num_chunks)
                .await;
        let upstream_addr = format!("127.0.0.1:{}", upstream.addr.port());

        let (addr, _in_flight, _handle, _shutdown_tx) =
            start_test_https_server_with_upstream(idle_timeout, upstream_addr).await;

        let mut tls_stream = connect_tls(addr).await;

        tls_stream
            .write_all(b"GET / HTTP/1.1\r\nHost: test.local\r\nConnection: keep-alive\r\n\r\n")
            .await
            .unwrap();

        // Read the response headers + as much body as the server sends before
        // closing the connection (or before a generous test deadline).
        let mut buf = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let mut tmp = [0u8; 4096];
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, tls_stream.read(&mut tmp)).await {
                Ok(Ok(0)) => break,
                Ok(Ok(n)) => buf.extend_from_slice(&tmp[..n]),
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Ok(Err(e)) => panic!("unexpected read error: {e:?}"),
                Err(_) => break,
            }
        }

        let response = String::from_utf8_lossy(&buf);

        // The response must contain every chunk the upstream emitted, in
        // order. If the watchdog killed the connection mid-stream, later
        // chunks will be missing. We check for each chunk as a separate
        // substring (in order) rather than a single contiguous string
        // because HTTP chunked transfer-encoding interleaves frame
        // delimiters ("\r\n3\r\n") between data chunks.
        let mut search_from = 0;
        for i in 0..num_chunks {
            let needle = format!("<{i}>");
            match response[search_from..].find(&needle) {
                Some(pos) => search_from += pos + needle.len(),
                None => {
                    panic!(
                        "streaming body was truncated — watchdog killed the connection mid-stream.\n\
                         missing chunk {i:?} ({needle:?}) after byte {search_from}.\n\
                         expected {num_chunks} chunks (<0>..<{n}>, n={n}).\n\
                         got: {response:?}",
                        n = num_chunks - 1,
                    );
                }
            }
        }

        let _ = upstream.shutdown_tx.send(());
    }

    // Reproducer for review #010 C3: a client that opens a TCP connection but
    // never sends a TLS ClientHello must not hold its FD + semaphore permit
    // indefinitely. The server must close the stalled handshake after
    // tls_handshake_timeout and release the permit.
    #[tokio::test]
    async fn stalled_tls_handshake_closed_after_timeout_and_permit_released() {
        let handshake_timeout = Duration::from_millis(300);
        let upstream = helpers::http_test_helper::TestUpstream::spawn_ok().await;
        let upstream_addr = format!("127.0.0.1:{}", upstream.addr.port());
        let (addr, in_flight, _handle, _shutdown_tx) =
            start_test_https_server_with_timeouts(
                Duration::from_secs(60),
                handshake_timeout,
                upstream_addr,
            )
            .await;

        let stalled = tokio::net::TcpStream::connect(addr).await.unwrap();
        // Hold the connection open without sending anything (stalled handshake).

        // Wait past the handshake timeout.
        tokio::time::sleep(handshake_timeout + Duration::from_millis(500)).await;

        // The server must have dropped the stalled connection: reading from it
        // should yield EOF (or an error), not hang.
        let mut stalled = stalled;
        let mut buf = [0u8; 16];
        let read_result =
            tokio::time::timeout(Duration::from_secs(2), stalled.read(&mut buf)).await;
        let closed = match read_result {
            Err(_) => panic!("stalled handshake was not closed by the server"),
            Ok(Ok(0)) => true,
            Ok(Ok(_)) => false,
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => true,
            Ok(Err(_)) => true,
        };
        assert!(
            closed,
            "server should close stalled TLS handshake after timeout"
        );

        // The semaphore permit and in-flight guard must have been released.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            in_flight.count(),
            0,
            "in-flight count should return to 0 after stalled handshake closed"
        );

        let _ = upstream.shutdown_tx.send(());
    }

    // A real TLS handshake must complete comfortably within the timeout —
    // the timeout must only kill stalled handshakes, not legitimate clients.
    #[tokio::test]
    async fn real_handshake_completes_within_handshake_timeout() {
        let handshake_timeout = Duration::from_millis(300);
        let upstream = helpers::http_test_helper::TestUpstream::spawn_ok().await;
        let upstream_addr = format!("127.0.0.1:{}", upstream.addr.port());
        let (addr, in_flight, _handle, _shutdown_tx) =
            start_test_https_server_with_timeouts(
                Duration::from_secs(60),
                handshake_timeout,
                upstream_addr,
            )
            .await;

        let mut tls_stream = connect_tls(addr).await;

        tls_stream
            .write_all(b"GET / HTTP/1.1\r\nHost: test.local\r\nConnection: keep-alive\r\n\r\n")
            .await
            .unwrap();

        let mut buf = vec![0u8; 4096];
        let n = tokio::time::timeout(Duration::from_secs(2), tls_stream.read(&mut buf))
            .await
            .expect("timeout waiting for response")
            .expect("read error");
        let response = String::from_utf8_lossy(&buf[..n]);
        assert!(
            response.starts_with("HTTP/1.1 200 OK"),
            "expected a real 200 round-trip, got: {response}"
        );
        assert_eq!(in_flight.count(), 1, "connection should remain in-flight");

        let _ = upstream.shutdown_tx.send(());
    }

    // Reproducer for review #010 C4: the connection semaphore must be shared
    // across listeners. Two listeners with a shared cap of 2 must admit only
    // 2 concurrent connections total — the third connection, hitting either
    // listener, must wait until a slot frees.
    #[tokio::test]
    async fn connection_semaphore_is_shared_across_listeners() {
        let conn_sem = reverse_proxy::server::ConnectionSemaphore::new(2);

        let upstream = helpers::http_test_helper::TestUpstream::spawn_ok().await;
        let upstream_addr = format!("127.0.0.1:{}", upstream.addr.port());

        let (addr1, _in_flight1, _h1, _s1) = spawn_test_https_server(
            Duration::from_secs(60),
            Duration::from_secs(10),
            upstream_addr.clone(),
            conn_sem.clone(),
        )
        .await;
        let (addr2, _in_flight2, _h2, _s2) = spawn_test_https_server(
            Duration::from_secs(60),
            Duration::from_secs(10),
            upstream_addr,
            conn_sem.clone(),
        )
        .await;

        // Two live connections saturate the shared pool: one per listener.
        let tls1 = connect_tls(addr1).await;
        let tls2 = connect_tls(addr2).await;

        // A third connection (racing against listener 1) must not complete its
        // handshake: the accept loop parks it on the shared semaphore before
        // TLS ever starts.
        let (third_tx, third_rx) = tokio::sync::oneshot::channel();
        let third_task = tokio::spawn(async move {
            let stream = connect_tls(addr1).await;
            let _ = third_tx.send(stream);
        });

        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            third_rx.is_empty(),
            "third connection must be capped by the shared semaphore"
        );

        // Release one slot; the parked third connection must now get through.
        drop(tls2);

        let mut tls3 = tokio::time::timeout(Duration::from_secs(5), third_rx)
            .await
            .expect("third connection should complete after a permit is released")
            .expect("third connection task should not panic");

        tls3.write_all(b"GET / HTTP/1.1\r\nHost: test.local\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();

        let mut buf = vec![0u8; 4096];
        let n = tokio::time::timeout(Duration::from_secs(5), tls3.read(&mut buf))
            .await
            .expect("timeout waiting for response")
            .expect("read error");
        let response = String::from_utf8_lossy(&buf[..n]);
        assert!(
            response.starts_with("HTTP/1.1 200 OK"),
            "expected a real 200 round-trip on the capped connection, got: {response}"
        );

        third_task.abort();
        drop(tls1);
        drop(tls3);
        let _ = upstream.shutdown_tx.send(());
    }
}

mod chain_hygiene_tests {
    use super::helpers::chain_fixture;
    use super::helpers::log_capture::capture_events;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_rustls::TlsAcceptor;
    use tokio_rustls::{rustls};

    use reverse_proxy::tls::chain::{trim_served_chain, DEFAULT_MAX_SERVED_CHAIN_CERTS};
    use reverse_proxy::tls::config::{build_manual_server_config_from_certs, load_certs};

    #[test]
    fn trim_on_diagnostic_chain_drops_self_signed_root_keeps_cross_signed() {
        let fixture = chain_fixture::generate_diagnostic_chain();
        let trimmed = trim_served_chain(&fixture.chain, DEFAULT_MAX_SERVED_CHAIN_CERTS);
        assert_eq!(trimmed.len(), 3);
        assert_eq!(trimmed[0], fixture.chain[0]);
        assert_eq!(trimmed[1], fixture.chain[1]);
        assert_eq!(trimmed[2], fixture.chain[2]);
    }

    #[test]
    fn trim_respects_max_served_chain_certs_knob() {
        let fixture = chain_fixture::generate_diagnostic_chain();
        let trimmed = trim_served_chain(&fixture.chain, 2);
        assert_eq!(trimmed.len(), 2);
        assert_eq!(trimmed[0], fixture.chain[0]);
        assert_eq!(trimmed[1], fixture.chain[1]);
    }

    #[test]
    fn trim_truncation_always_warns_with_counts() {
        let fixture = chain_fixture::generate_diagnostic_chain();
        let events = capture_events(|| {
            let trimmed = trim_served_chain(&fixture.chain, 2);
            assert_eq!(trimmed.len(), 2);
        });
        let warn = events
            .iter()
            .find(
                |e| e.level == "WARN" && e.field_value("rule") == "max_served_chain_certs truncation",
            )
            .expect("truncation WARN expected");
        assert_eq!(warn.field_value("dropped"), "1");
        assert_eq!(warn.field_value("max_served_chain_certs"), "2");
        assert!(events.iter().any(
            |e| e.level == "WARN" && e.field_value("rule") == "self-signed trailing trust-anchor"
        ));
    }

    #[test]
    fn load_certs_rejects_ca_first_bundle_at_startup() {
        let dir = tempfile::tempdir().unwrap();
        let (bundle, _key) = chain_fixture::generate_ca_and_leaf_pem();
        let cut =
            bundle.find("-----END CERTIFICATE-----").unwrap() + "-----END CERTIFICATE-----".len();
        let (leaf_pem, ca_pem) = bundle.split_at(cut);
        let cert_path = dir.path().join("bundle-ca-first.pem");
        std::fs::write(&cert_path, format!("{ca_pem}\n{leaf_pem}")).unwrap();
        let err = load_certs(cert_path.to_str().unwrap()).unwrap_err();
        assert!(err.to_string().contains("CA certificate"));
        assert!(err.to_string().contains("leaf-first"));
    }

    #[test]
    fn load_certs_accepts_leaf_first_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let (bundle, _) = chain_fixture::generate_ca_and_leaf_pem();
        let cert_path = dir.path().join("bundle-leaf-first.pem");
        std::fs::write(&cert_path, bundle).unwrap();
        let certs = load_certs(cert_path.to_str().unwrap()).unwrap();
        assert_eq!(certs.len(), 2);
    }

    #[test]
    fn load_certs_warns_when_bundle_exceeds_three_certs() {
        let fixture = chain_fixture::generate_diagnostic_chain();
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("bundle-4.pem");
        std::fs::write(&cert_path, fixture.chain_pem).unwrap();
        let events = capture_events(|| {
            let certs = load_certs(cert_path.to_str().unwrap()).unwrap();
            assert_eq!(certs.len(), 4);
        });
        assert!(events
            .iter()
            .any(|e| e.level == "WARN" && e.field_value("expected_max") == "3"));
    }

    #[test]
    fn load_certs_logs_error_for_expired_leaf() {
        let dir = tempfile::tempdir().unwrap();
        let (cert_pem, _key_pem) = chain_fixture::expired_leaf_pem();
        let cert_path = dir.path().join("expired.pem");
        std::fs::write(&cert_path, cert_pem).unwrap();
        let events = capture_events(|| {
            load_certs(cert_path.to_str().unwrap()).unwrap();
        });
        let err = events
            .iter()
            .find(|e| e.level == "ERROR")
            .expect("ERROR expected");
        assert!(err.field_value("path").contains("expired.pem"));
    }

    #[test]
    fn load_certs_warns_when_leaf_expires_within_seven_days() {
        let dir = tempfile::tempdir().unwrap();
        let cert_pem = chain_fixture::expiring_soon_leaf_pem();
        let cert_path = dir.path().join("soon.pem");
        std::fs::write(&cert_path, cert_pem).unwrap();
        let events = capture_events(|| {
            load_certs(cert_path.to_str().unwrap()).unwrap();
        });
        assert!(
            events
                .iter()
                .any(|e| e.level == "WARN" && e.field_value("path").contains("soon.pem")),
            "expected an expiry warning for the expiring-soon leaf, got {events:?}"
        );
    }

    fn make_client_config(
        anchor: &rustls::pki_types::CertificateDer<'static>,
    ) -> Arc<rustls::ClientConfig> {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(anchor.clone()).unwrap();
        Arc::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
        )
    }

    async fn start_tls_server(server_config: rustls::ServerConfig) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(server_config));
        tokio::spawn(async move {
            loop {
                if let Ok((stream, _)) = listener.accept().await {
                    let acceptor = acceptor.clone();
                    tokio::spawn(async move {
                        if let Ok(_tls) = acceptor.accept(stream).await {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    });
                }
            }
        });
        addr
    }

    async fn connect_tls(
        addr: SocketAddr,
        config: Arc<rustls::ClientConfig>,
    ) -> tokio_rustls::client::TlsStream<TcpStream> {
        let connector = tokio_rustls::TlsConnector::from(config);
        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let server_name = rustls::pki_types::ServerName::try_from("test.local".to_string()).unwrap();
        connector.connect(server_name, stream).await.unwrap()
    }

    #[tokio::test]
    async fn trimmed_chain_handshakes_with_client_anchored_on_second_root() {
        let fixture = chain_fixture::generate_diagnostic_chain();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(fixture.leaf_key_der.clone()),
        );
        let server_config = build_manual_server_config_from_certs(
            fixture.chain.clone(),
            key,
            DEFAULT_MAX_SERVED_CHAIN_CERTS,
        )
        .unwrap();
        let addr = start_tls_server(server_config).await;
        let client = connect_tls(addr, make_client_config(&fixture.root_x2_anchor)).await;
        drop(client);
    }

    #[tokio::test]
    async fn trimmed_chain_handshakes_with_client_anchored_on_le_root() {
        let fixture = chain_fixture::generate_diagnostic_chain();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(fixture.leaf_key_der.clone()),
        );
        let server_config = build_manual_server_config_from_certs(
            fixture.chain.clone(),
            key,
            DEFAULT_MAX_SERVED_CHAIN_CERTS,
        )
        .unwrap();
        let addr = start_tls_server(server_config).await;
        let client = connect_tls(addr, make_client_config(&fixture.root_ye_anchor)).await;
        drop(client);
    }

    #[tokio::test]
    async fn max_served_chain_certs_two_anchors_on_first_root() {
        let fixture = chain_fixture::generate_diagnostic_chain();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(fixture.leaf_key_der.clone()),
        );
        let server_config =
            build_manual_server_config_from_certs(fixture.chain.clone(), key, 2).unwrap();
        let addr = start_tls_server(server_config).await;
        let client = connect_tls(addr, make_client_config(&fixture.root_ye_anchor)).await;
        drop(client);
    }
}

mod hsts_tests {
    use super::*;

    const HSTS_HEADER: &str = "strict-transport-security";
    const DEFAULT_RATE_LIMIT: RateLimitConfig = RateLimitConfig {
        requests_per_second: 100,
        burst: 100,
    };

    fn hsts_site(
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

    async fn build_hsts_router(
        sites: Vec<SiteConfig>,
        rate_limit: RateLimitConfig,
    ) -> (axum::Router, Arc<ArcSwap<DynamicConfig>>) {
        let config = DynamicConfig::from_sites(
            sites,
            rate_limit,
            BodyConfig {
                limit_bytes: 104857600,
            },
        );
        let config_arc = Arc::new(ArcSwap::from_pointee(config));
        let proxy_state = Arc::new(reverse_proxy::proxy::ProxyState {
            config: config_arc.clone(),
            http_client: reverse_proxy::proxy::create_http_client(),
            https_client: reverse_proxy::proxy::create_https_client(
                reverse_proxy::proxy::create_client_tls_config().expect("client TLS config"),
            )
            .expect("https client"),
            client_tls_config: reverse_proxy::proxy::create_client_tls_config().expect("client TLS config"),
            ws_refusal_coalescer: reverse_proxy::proxy::RefusalWarnCoalescer::default(),
        });
        let rate_limiter =
            Arc::new(reverse_proxy::rate_limit::RateLimiter::new(config_arc.clone()));
        let router =
            reverse_proxy::proxy::build_router(proxy_state, config_arc.clone(), rate_limiter);
        (router, config_arc)
    }

    async fn build_hsts_router_with_upstream(
        sites: Vec<SiteConfig>,
        rate_limit: RateLimitConfig,
    ) -> (
        axum::Router,
        Arc<ArcSwap<DynamicConfig>>,
        helpers::http_test_helper::TestUpstream,
    ) {
        let upstream = helpers::http_test_helper::TestUpstream::spawn_ok().await;
        let upstream_addr = format!("127.0.0.1:{}", upstream.addr.port());
        let sites = sites
            .into_iter()
            .map(|mut s| {
                if !s.upstream.contains(':') {
                    s.upstream = upstream_addr.clone();
                }
                s
            })
            .collect();
        let (router, config_arc) = build_hsts_router(sites, rate_limit).await;
        (router, config_arc, upstream)
    }

    fn proxy_request(host: &str, path: &str) -> axum::http::Request<axum::body::Body> {
        let mut req = axum::http::Request::builder()
            .method("GET")
            .uri(path)
            .header("host", host)
            .body(axum::body::Body::empty())
            .unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(
            std::net::SocketAddr::from(([127, 0, 0, 1], 54324)),
        ));
        req
    }

    #[tokio::test]
    async fn upstream_response_no_hsts_by_default() {
        let (router, _config, upstream) =
            build_hsts_router_with_upstream(vec![make_site_config("placeholder")], DEFAULT_RATE_LIMIT)
                .await;

        let resp = router
            .oneshot(proxy_request("test.local", "/"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert!(resp.headers().get(HSTS_HEADER).is_none());

        let _ = upstream.shutdown_tx.send(());
    }

    #[tokio::test]
    async fn upstream_response_hsts_max_age_only() {
        let (router, _config, upstream) = build_hsts_router_with_upstream(
            vec![hsts_site("test.local", "placeholder", 86400, false, false)],
            DEFAULT_RATE_LIMIT,
        )
        .await;

        let resp = router
            .oneshot(proxy_request("test.local", "/"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert_eq!(
            resp.headers().get(HSTS_HEADER).unwrap(),
            "max-age=86400"
        );

        let _ = upstream.shutdown_tx.send(());
    }

    #[tokio::test]
    async fn upstream_response_hsts_full_form_with_flags() {
        let (router, _config, upstream) = build_hsts_router_with_upstream(
            vec![hsts_site("test.local", "placeholder", 15552000, true, true)],
            DEFAULT_RATE_LIMIT,
        )
        .await;

        let resp = router
            .oneshot(proxy_request("test.local", "/"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert_eq!(
            resp.headers().get(HSTS_HEADER).unwrap(),
            "max-age=15552000; includeSubDomains; preload"
        );

        let _ = upstream.shutdown_tx.send(());
    }

    #[tokio::test]
    async fn upstream_hsts_header_replaced_not_duplicated() {
        let upstream = helpers::http_test_helper::TestUpstream::spawn(|| {
            axum::Router::new().route(
                "/",
                axum::routing::get(|| async {
                    ([("strict-transport-security", "max-age=999999999")], "ok")
                }),
            )
        })
        .await;
        let upstream_addr = format!("127.0.0.1:{}", upstream.addr.port());

        let (router, _config) = build_hsts_router(
            vec![hsts_site("test.local", &upstream_addr, 3600, false, false)],
            DEFAULT_RATE_LIMIT,
        )
        .await;

        let resp = router
            .oneshot(proxy_request("test.local", "/"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let values: Vec<_> = resp
            .headers()
            .get_all(HSTS_HEADER)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect();
        assert_eq!(values, vec!["max-age=3600"]);

        let _ = upstream.shutdown_tx.send(());
    }

    #[tokio::test]
    async fn proxy_generated_404_unknown_subdomain_carries_hsts() {
        let (router, _config) = build_hsts_router(
            vec![hsts_site("test.hsts.local", "127.0.0.1:8080", 86400, true, false)],
            DEFAULT_RATE_LIMIT,
        )
        .await;

        let resp = router
            .oneshot(proxy_request("unknown.test.hsts.local", "/"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::NOT_FOUND);
        assert_eq!(
            resp.headers().get(HSTS_HEADER).unwrap(),
            "max-age=86400; includeSubDomains"
        );
    }

    #[tokio::test]
    async fn proxy_generated_404_unrelated_host_no_hsts() {
        let (router, _config) = build_hsts_router(
            vec![hsts_site("test.hsts.local", "127.0.0.1:8080", 86400, true, false)],
            DEFAULT_RATE_LIMIT,
        )
        .await;

        let resp = router
            .oneshot(proxy_request("unrelated.host", "/"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::NOT_FOUND);
        assert!(resp.headers().get(HSTS_HEADER).is_none());
    }

    #[tokio::test]
    async fn proxy_generated_429_carries_hsts() {
        let upstream = helpers::http_test_helper::TestUpstream::spawn_ok().await;
        let upstream_addr = format!("127.0.0.1:{}", upstream.addr.port());

        let (router, _config) = build_hsts_router(
            vec![hsts_site("test.local", &upstream_addr, 86400, false, false)],
            RateLimitConfig {
                requests_per_second: 10,
                burst: 1,
            },
        )
        .await;

        let resp = router
            .clone()
            .oneshot(proxy_request("test.local", "/"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert!(resp.headers().get(HSTS_HEADER).is_some());

        let resp = router
            .oneshot(proxy_request("test.local", "/"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            resp.headers().get(HSTS_HEADER).unwrap(),
            "max-age=86400"
        );

        let _ = upstream.shutdown_tx.send(());
    }

    #[tokio::test]
    async fn proxy_generated_502_carries_hsts() {
        let (router, _config) = build_hsts_router(
            vec![hsts_site("test.local", "127.0.0.1:9", 86400, false, false)],
            DEFAULT_RATE_LIMIT,
        )
        .await;

        let resp = router
            .oneshot(proxy_request("test.local", "/"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::BAD_GATEWAY);
        assert_eq!(
            resp.headers().get(HSTS_HEADER).unwrap(),
            "max-age=86400"
        );
    }

    #[tokio::test]
    async fn upgrade_claim_path_response_carries_hsts() {
        let (router, _config) = build_hsts_router(
            vec![SiteConfig {
                enable_websockets: true,
                ..hsts_site("test.local", "127.0.0.1:8080", 86400, false, false)
            }],
            DEFAULT_RATE_LIMIT,
        )
        .await;

        let mut req = proxy_request("test.local", "/-/ws");
        req.headers_mut()
            .insert(axum::http::header::CONNECTION, "upgrade".parse().unwrap());
        req.headers_mut()
            .insert(axum::http::header::UPGRADE, "websocket".parse().unwrap());

        let resp = router.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::BAD_GATEWAY);
        assert_eq!(
            resp.headers().get(HSTS_HEADER).unwrap(),
            "max-age=86400"
        );
    }

    #[tokio::test]
    async fn upgrade_refusal_response_carries_hsts() {
        let (router, _config) = build_hsts_router(
            vec![SiteConfig {
                enable_websockets: true,
                ..hsts_site("test.local", "127.0.0.1:8080", 86400, false, false)
            }],
            DEFAULT_RATE_LIMIT,
        )
        .await;

        let mut req = proxy_request("test.local", "/-/ws");
        req.headers_mut()
            .insert(axum::http::header::CONNECTION, "upgrade".parse().unwrap());
        req.headers_mut()
            .insert(axum::http::header::UPGRADE, "websocket".parse().unwrap());
        req.extensions_mut()
            .insert(hyper::ext::Protocol::from_static("websocket"));

        let resp = router.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::NOT_IMPLEMENTED);
        assert_eq!(
            resp.headers().get(HSTS_HEADER).unwrap(),
            "max-age=86400"
        );
    }

    #[tokio::test]
    async fn hot_reload_applies_hsts_without_restart() {
        let (router, config_arc, upstream) =
            build_hsts_router_with_upstream(vec![make_site_config("placeholder")], DEFAULT_RATE_LIMIT)
                .await;

        let resp = router
            .clone()
            .oneshot(proxy_request("test.local", "/"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert!(resp.headers().get(HSTS_HEADER).is_none());

        let upstream_addr = format!("127.0.0.1:{}", upstream.addr.port());
        let new_config = DynamicConfig::from_sites(
            vec![hsts_site("test.local", &upstream_addr, 86400, true, false)],
            DEFAULT_RATE_LIMIT,
            BodyConfig {
                limit_bytes: 104857600,
            },
        );
        config_arc.store(Arc::new(new_config));

        let resp = router
            .oneshot(proxy_request("test.local", "/"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert_eq!(
            resp.headers().get(HSTS_HEADER).unwrap(),
            "max-age=86400; includeSubDomains"
        );

        let _ = upstream.shutdown_tx.send(());
    }

    #[tokio::test]
    async fn hot_reload_disabling_hsts_removes_header() {
        let (router, config_arc, upstream) = build_hsts_router_with_upstream(
            vec![hsts_site("test.local", "placeholder", 86400, false, false)],
            DEFAULT_RATE_LIMIT,
        )
        .await;

        let upstream_addr = format!("127.0.0.1:{}", upstream.addr.port());
        let new_config = DynamicConfig::from_sites(
            vec![make_site_config(&upstream_addr)],
            DEFAULT_RATE_LIMIT,
            BodyConfig {
                limit_bytes: 104857600,
            },
        );
        config_arc.store(Arc::new(new_config));

        let resp = router
            .oneshot(proxy_request("test.local", "/"))
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert!(resp.headers().get(HSTS_HEADER).is_none());

        let _ = upstream.shutdown_tx.send(());
    }

    #[tokio::test]
    async fn http_redirect_listener_emits_no_hsts() {
        let config = make_redirect_listener_config("127.0.0.1", 0, 443);
        let (addr, handle) = reverse_proxy::tls::redirect::start_http_redirect_listener(&config)
            .await
            .unwrap();

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();

        let resp = client
            .get(format!("http://127.0.0.1:{}/", addr.port()))
            .header("Host", "example.com")
            .send()
            .await
            .unwrap();

        assert_eq!(resp.status(), reqwest::StatusCode::MOVED_PERMANENTLY);
        assert!(resp.headers().get(HSTS_HEADER).is_none());

        handle.abort();
    }

    #[tokio::test]
    async fn plaintext_health_endpoint_emits_no_hsts() {
        let (addr, handle) = reverse_proxy::health::start_health_check_listener(0, None, None)
            .await
            .unwrap();

        let client = reqwest::Client::new();
        let resp = client
            .get(format!("http://127.0.0.1:{}/health", addr.port()))
            .send()
            .await
            .unwrap();

        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert!(resp.headers().get(HSTS_HEADER).is_none());

        handle.abort();
    }

    #[tokio::test]
    async fn plaintext_admin_endpoint_emits_no_hsts() {
        use reverse_proxy::admin::auth::load_admin_key;

        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("admin-key");
        std::fs::write(&key_path, "hsts-admin-key").unwrap();
        let key_hash = load_admin_key(key_path.to_str().unwrap()).unwrap().unwrap();
        let key_hash_arc = Arc::new(ArcSwap::from_pointee(key_hash));

        let config_arc = Arc::new(ArcSwap::from_pointee(
            reverse_proxy::config::test_fixtures::test_dynamic_config(),
        ));
        let static_config = reverse_proxy::config::test_fixtures::test_static_config();
        let reload_handle = Arc::new(reverse_proxy::config::ConfigReloadHandle::new(
            config_arc,
            static_config,
            false,
        ));

        let admin_state = Arc::new(reverse_proxy::admin::handler::AdminState {
            reload_handle,
            config_path: dir.path().join("config.toml").to_string_lossy().to_string(),
            start_time: std::time::Instant::now(),
            key_hash: key_hash_arc.clone(),
            cert_health: Arc::new(
                reverse_proxy::tls::cert_health::TlsCertHealth::new(),
            ),
            connection_counters: reverse_proxy::server::InFlightCounter::new(),
        });

        let (addr, handle) = reverse_proxy::health::start_health_check_listener(
            0,
            Some(admin_state),
            Some(key_hash_arc),
        )
        .await
        .unwrap();

        let client = reqwest::Client::new();
        let resp = client
            .get(format!("http://127.0.0.1:{}/admin/status", addr.port()))
            .header("Authorization", "Bearer hsts-admin-key")
            .send()
            .await
            .unwrap();

        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert!(resp.headers().get(HSTS_HEADER).is_none());

        handle.abort();
    }

    #[tokio::test]
    async fn admin_status_reports_cert_expiry_and_acme_fields() {
        use reverse_proxy::admin::auth::load_admin_key;
        use reverse_proxy::tls::cert_health::TlsCertHealth;

        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("admin-key");
        std::fs::write(&key_path, "cert-status-key").unwrap();
        let key_hash = load_admin_key(key_path.to_str().unwrap()).unwrap().unwrap();
        let key_hash_arc = Arc::new(ArcSwap::from_pointee(key_hash));

        let config_arc = Arc::new(ArcSwap::from_pointee(
            reverse_proxy::config::test_fixtures::test_dynamic_config(),
        ));
        let static_config = reverse_proxy::config::test_fixtures::test_static_config();
        let reload_handle = Arc::new(reverse_proxy::config::ConfigReloadHandle::new(
            config_arc,
            static_config,
            false,
        ));

        let cert_health = Arc::new(TlsCertHealth::new());
        let expiry_secs = 1_900_000_000;
        cert_health.set_leaf_not_after(Some(expiry_secs));
        cert_health.set_renewal_active(true);
        cert_health.record_acme_event("deployed_new_cert");
        cert_health.record_acme_error("order");

        let admin_state = Arc::new(reverse_proxy::admin::handler::AdminState {
            reload_handle,
            config_path: dir.path().join("config.toml").to_string_lossy().to_string(),
            start_time: std::time::Instant::now(),
            key_hash: key_hash_arc.clone(),
            cert_health,
            connection_counters: reverse_proxy::server::InFlightCounter::new(),
        });

        let (addr, handle) = reverse_proxy::health::start_health_check_listener(
            0,
            Some(admin_state),
            Some(key_hash_arc),
        )
        .await
        .unwrap();

        let client = reqwest::Client::new();
        let resp = client
            .get(format!("http://127.0.0.1:{}/admin/status", addr.port()))
            .header("Authorization", "Bearer cert-status-key")
            .send()
            .await
            .unwrap();

        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = resp.json().await.unwrap();
        let expected_days =
            (1_900_000_000 - std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64)
                / 86_400;
        assert_eq!(body["days_to_expiry"], expected_days);
        assert_eq!(body["renewal_active"], true);
        assert_eq!(body["last_acme_event"]["kind"], "deployed_new_cert");
        assert!(body["last_acme_event"]["timestamp_secs"].is_number());
        assert_eq!(body["last_acme_error"]["kind"], "order");
        assert!(body["last_acme_error"]["timestamp_secs"].is_number());

        handle.abort();
    }
}

#[test]
fn fail2ban_badbots_connect_failregex_keeps_ws_path_lookahead() {
    const BADBOTS_FILTER: &str =
        include_str!("../deploy/fail2ban/filter.d/reverse-proxy-badbots.conf");

    let connect_line = BADBOTS_FILTER
        .lines()
        .find(|line| line.contains("(PROPFIND|CONNECT)"))
        .expect("badbots filter must keep a failregex line covering CONNECT");

    assert!(
        connect_line.contains(r"(?!path=/-/ws\b)"),
        "CONNECT failregex must keep the /-/ws negative lookahead to avoid self-banning the proxy's own websocket endpoints; line was: {connect_line}"
    );
    assert!(
        connect_line.contains("client_ip=<HOST>"),
        "CONNECT failregex must still anchor on the client_ip field; line was: {connect_line}"
    );
    assert!(
        connect_line.contains(r"method=(PROPFIND|CONNECT)"),
        "CONNECT failregex must still match CONNECT requests; line was: {connect_line}"
    );
}

mod ws_upgrade_tests {
    use super::*;
    use crate::helpers::tls_harness;
    use crate::helpers::ws_fixture;

    const ECHO_TIMEOUT: Duration = Duration::from_secs(10);
    const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(5);
    const DEAD_UPSTREAM_PORT: u16 = 1;

    async fn spawn_ws_proxy(
        upstream: &str,
        enable_websockets: bool,
        max_connections: usize,
    ) -> tls_harness::HttpsProxy {
        let site = tls_harness::ws_site_config(upstream, enable_websockets);
        tls_harness::HttpsProxy::spawn(site, max_connections).await
    }

    // S1: h1 Connection: Upgrade through the real TLS listener claims the
    // upgrade, relays the upstream 101 handshake and splices the connection so
    // websocket frames echoed by the upstream arrive back at the client verbatim.
    #[tokio::test]
    async fn h1_upgrade_echoes_websocket_frames_bidirectionally_through_tls_listener() {
        let upstream_port = ws_fixture::spawn_ws_echo_upstream().await.port();
        let proxy = spawn_ws_proxy(
            &format!("127.0.0.1:{upstream_port}"),
            true,
            16,
        )
        .await;

        let mut ws = ws_fixture::connect_websocket_through_proxy(
            proxy.addr,
            tls_harness::TEST_HOST,
            "/-/ws",
        )
        .await;

        ws_fixture::send_text(&mut ws, "frame-alpha").await;
        assert_eq!(
            ws_fixture::recv_text(&mut ws, ECHO_TIMEOUT).await,
            "frame-alpha"
        );

        ws_fixture::send_binary(&mut ws, b"\x00\x01binary-frame").await;
        assert_eq!(
            ws_fixture::recv_binary(&mut ws, ECHO_TIMEOUT).await,
            b"\x00\x01binary-frame"
        );

        ws_fixture::send_text(&mut ws, "frame-omega").await;
        assert_eq!(
            ws_fixture::recv_text(&mut ws, ECHO_TIMEOUT).await,
            "frame-omega"
        );
    }

    // S1 teardown, client direction: dropping the client mid-stream must end
    // the splice and release the semaphore permit + in-flight slot (review
    // #007 C1 / #011 C1 accounting).
    #[tokio::test]
    async fn ws_client_teardown_mid_stream_releases_permit_and_in_flight_slot() {
        let upstream_port = ws_fixture::spawn_ws_echo_upstream().await.port();
        let proxy = spawn_ws_proxy(
            &format!("127.0.0.1:{upstream_port}"),
            true,
            1,
        )
        .await;

        let mut ws = ws_fixture::connect_websocket_through_proxy(
            proxy.addr,
            tls_harness::TEST_HOST,
            "/-/ws",
        )
        .await;

        ws_fixture::send_text(&mut ws, "teardown-probe").await;
        assert_eq!(
            ws_fixture::recv_text(&mut ws, ECHO_TIMEOUT).await,
            "teardown-probe",
            "splice must be live before teardown"
        );

        drop(ws);

        proxy.await_idle(TEARDOWN_TIMEOUT + ECHO_TIMEOUT).await;
    }

    // S1 teardown, upstream direction: an upstream that drops its end
    // mid-stream must release the permit/in-flight slot and terminate the
    // client connection.
    #[tokio::test]
    async fn ws_upstream_teardown_mid_stream_releases_permit_and_terminates_client() {
        let upstream_port = ws_fixture::spawn_ws_echo_then_drop_upstream(1).await.port();
        let proxy = spawn_ws_proxy(
            &format!("127.0.0.1:{upstream_port}"),
            true,
            1,
        )
        .await;

        let mut ws = ws_fixture::connect_websocket_through_proxy(
            proxy.addr,
            tls_harness::TEST_HOST,
            "/-/ws",
        )
        .await;

        ws_fixture::send_text(&mut ws, "only-echo-survives").await;
        assert_eq!(
            ws_fixture::recv_text(&mut ws, ECHO_TIMEOUT).await,
            "only-echo-survives",
            "first frame must round-trip before the upstream drops"
        );

        ws_fixture::send_text(&mut ws, "frame-into-the-void").await;
        ws_fixture::expect_ws_termination(&mut ws, TEARDOWN_TIMEOUT + ECHO_TIMEOUT).await;

        drop(ws);
        proxy.await_idle(TEARDOWN_TIMEOUT + ECHO_TIMEOUT).await;
    }

    // S1: upgrade request to a dead upstream answers 502, lets the client
    // close its socket cleanly (no hang, no upgrade) and releases the FD/permit.
    #[tokio::test]
    async fn ws_upgrade_to_dead_upstream_answers_502_closes_client_and_releases_resources() {
        let proxy = spawn_ws_proxy(&format!("127.0.0.1:{DEAD_UPSTREAM_PORT}"), true, 1).await;

        let mut tls_stream = tls_harness::connect_tls(proxy.addr).await;
        use tokio::io::AsyncWriteExt;
        tls_stream
            .write_all(tls_harness::WS_HANDSHAKE_REQUEST)
            .await
            .unwrap();

        let response = tls_harness::read_http_response(&mut tls_stream).await;
        assert!(
            response.starts_with("HTTP/1.1 502 Bad Gateway"),
            "expected 502 for unreachable upstream, got:\n{response}"
        );
        assert!(
            !response.to_ascii_lowercase().contains("101 switching protocols"),
            "dead upstream must never yield a 101; got:\n{response}"
        );

        drop(tls_stream);

        proxy.await_idle(TEARDOWN_TIMEOUT).await;
    }

    // S1: with enable_websockets = false the proxy strips the hop-by-hop
    // upgrade headers and forwards as a plain request; the upstream's own
    // 426 is relayed faithfully and a 101 is never served.
    #[tokio::test]
    async fn websockets_disabled_strips_upgrade_headers_and_relays_upstream_426() {
        let upstream =
            helpers::http_test_helper::TestUpstream::spawn(|| {
                axum::Router::new().route(
                    "/-/ws",
                    get(|req: axum::extract::Request| async move {
                        let connection = req.headers().get("connection").is_some();
                        let upgrade = req.headers().get("upgrade").is_some();
                        let body = format!("connection={connection}|upgrade={upgrade}");
                        (axum::http::StatusCode::UPGRADE_REQUIRED, body)
                    }),
                )
            })
            .await;
        let proxy = spawn_ws_proxy(
            &format!("127.0.0.1:{}", upstream.addr.port()),
            false,
            16,
        )
        .await;

        let mut tls_stream = tls_harness::connect_tls(proxy.addr).await;
        use tokio::io::AsyncWriteExt;
        tls_stream
            .write_all(tls_harness::WS_HANDSHAKE_REQUEST)
            .await
            .unwrap();

        let response = tls_harness::read_http_response(&mut tls_stream).await;
        assert!(
            response.starts_with("HTTP/1.1 426 Upgrade Required"),
            "upstream status must be relayed faithfully (426), got:\n{response}"
        );
        assert!(
            !response.to_ascii_lowercase().contains("101 switching protocols"),
            "a 101 must never be served when websockets are disabled; got:\n{response}"
        );
        let body = response
            .split_once("\r\n\r\n")
            .map(|(_, body)| body.trim())
            .unwrap_or_default();
        assert_eq!(
            body, "connection=false|upgrade=false",
            "upgrade headers must be stripped before forwarding; upstream saw: {response}"
        );

        drop(tls_stream);
        proxy.await_idle(TEARDOWN_TIMEOUT).await;
        let _ = upstream.shutdown_tx.send(());
    }

    // S1: an upgrade-shaped request targeted at a non-websocket route on a
    // live upstream is claimed by the proxy and the upstream's normal status
    // (200 here) is forwarded verbatim — no 101, no 501.
    #[tokio::test]
    async fn upgrade_request_to_non_ws_route_relays_upstream_status_faithfully() {
        let upstream = helpers::http_test_helper::TestUpstream::spawn(|| {
            axum::Router::new().route(
                "/plain",
                get(|| async { axum::http::StatusCode::OK }),
            )
        })
        .await;
        let proxy = spawn_ws_proxy(
            &format!("127.0.0.1:{}", upstream.addr.port()),
            true,
            16,
        )
        .await;

        let mut tls_stream = tls_harness::connect_tls(proxy.addr).await;
        use tokio::io::AsyncWriteExt;
        let request = b"GET /plain HTTP/1.1\r\nhost: test.local\r\n\
             upgrade: websocket\r\nconnection: Upgrade\r\n\
             sec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             sec-websocket-version: 13\r\n\r\n";
        tls_stream.write_all(request).await.unwrap();

        let response = tls_harness::read_http_response(&mut tls_stream).await;
        assert!(
            response.starts_with("HTTP/1.1 200 OK"),
            "upstream status must be forwarded faithfully, got:\n{response}"
        );
        assert!(
            !response.to_ascii_lowercase().contains("switching protocols"),
            "a non-websocket route must never yield an upgrade; got:\n{response}"
        );

        drop(tls_stream);
        proxy.await_idle(TEARDOWN_TIMEOUT).await;
        let _ = upstream.shutdown_tx.send(());
    }

    // C2 (review #011): full RFC 8441 handshake over an h2-ALPN connection —
    // extended CONNECT (:protocol: websocket) completes 200-through-the-proxy,
    // the proxy translates it to an RFC 6455 h1 handshake upstream and splices
    // the streams, so real websocket frames echo bidirectionally.
    struct H2Duplex {
        recv: h2::RecvStream,
        send: h2::SendStream<hyper::body::Bytes>,
        buffered: Vec<u8>,
    }

    impl tokio::io::AsyncRead for H2Duplex {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            if !self.buffered.is_empty() {
                let n = std::cmp::min(self.buffered.len(), buf.remaining());
                let drained: Vec<u8> = self.buffered.drain(..n).collect();
                buf.put_slice(&drained);
                return std::task::Poll::Ready(Ok(()));
            }
            match self.recv.poll_data(cx) {
                std::task::Poll::Ready(Some(Ok(data))) => {
                    let _ = self.recv.flow_control().release_capacity(data.len());
                    let n = std::cmp::min(data.len(), buf.remaining());
                    buf.put_slice(&data[..n]);
                    if n < data.len() {
                        self.buffered = data[n..].to_vec();
                    }
                    std::task::Poll::Ready(Ok(()))
                }
                std::task::Poll::Ready(Some(Err(e))) => {
                    std::task::Poll::Ready(Err(std::io::Error::other(e)))
                }
                std::task::Poll::Ready(None) => std::task::Poll::Ready(Ok(())),
                std::task::Poll::Pending => std::task::Poll::Pending,
            }
        }
    }

    impl tokio::io::AsyncWrite for H2Duplex {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            let send = &mut self.get_mut().send;
            send.reserve_capacity(buf.len());
            while send.capacity() == 0 {
                match send.poll_capacity(cx) {
                    std::task::Poll::Ready(Some(Ok(0))) => {}
                    std::task::Poll::Ready(Some(Ok(_))) => break,
                    std::task::Poll::Ready(Some(Err(e))) => {
                        return std::task::Poll::Ready(Err(std::io::Error::other(
                            e,
                        )));
                    }
                    std::task::Poll::Ready(None) => {
                        return std::task::Poll::Ready(Err(std::io::Error::new(
                            std::io::ErrorKind::BrokenPipe,
                            "h2 send stream closed",
                        )));
                    }
                    std::task::Poll::Pending => return std::task::Poll::Pending,
                }
            }
            let n = std::cmp::min(buf.len(), send.capacity());
            send.send_data(hyper::body::Bytes::copy_from_slice(&buf[..n]), false)
                .map_err(std::io::Error::other)?;
            std::task::Poll::Ready(Ok(n))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let send = &mut self.get_mut().send;
            send.send_data(hyper::body::Bytes::new(), true)
                .map_err(std::io::Error::other)?;
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn h2_extended_connect_websocket_completes_rfc8441_handshake_and_echoes() {
        let upstream_port = ws_fixture::spawn_ws_echo_upstream().await.port();
        let proxy = spawn_ws_proxy(
            &format!("127.0.0.1:{upstream_port}"),
            true,
            16,
        )
        .await;

        let tls_stream = tls_harness::connect_tls_with_alpn(proxy.addr, Some(b"h2")).await;
        assert_eq!(
            tls_stream.get_ref().1.alpn_protocol(),
            Some(&b"h2"[..]),
            "test requires a real h2 connection"
        );

        let (mut sender, conn) = h2::client::handshake(tls_stream)
            .await
            .expect("h2 handshake");
        let conn_task = tokio::spawn(async move {
            let _ = conn.await;
        });

        let mut req = hyper::http::Request::builder()
            .method("CONNECT")
            .uri("https://test.local/-/ws")
            .body(())
            .unwrap();
        req.extensions_mut()
            .insert(h2::ext::Protocol::from_static("websocket"));

        let (resp, send_stream) = sender
            .send_request(req, false)
            .expect("send extended CONNECT");
        let response = tokio::time::timeout(Duration::from_secs(5), resp)
            .await
            .expect("extended CONNECT response timed out")
            .expect("h2 stream error");
        assert_eq!(
            response.status(),
            axum::http::StatusCode::OK,
            "RFC 8441 successful CONNECT response must be 2xx"
        );
        let (parts, body) = response.into_parts();
        assert!(
            parts.headers.get("transfer-encoding").is_none(),
            "successful extended CONNECT response must be a bare 2xx"
        );

        let duplex = H2Duplex {
            recv: body,
            send: send_stream,
            buffered: Vec::new(),
        };
        let mut ws = tokio_tungstenite::WebSocketStream::from_raw_socket(
            duplex,
            tokio_tungstenite::tungstenite::protocol::Role::Client,
            None,
        )
        .await;

        ws_fixture::send_text(&mut ws, "frame-alpha").await;
        assert_eq!(
            ws_fixture::recv_text(&mut ws, ECHO_TIMEOUT).await,
            "frame-alpha"
        );

        ws_fixture::send_binary(&mut ws, b"\x00\x01binary-over-h2").await;
        assert_eq!(
            ws_fixture::recv_binary(&mut ws, ECHO_TIMEOUT).await,
            b"\x00\x01binary-over-h2"
        );

        ws_fixture::send_text(&mut ws, "frame-omega").await;
        assert_eq!(
            ws_fixture::recv_text(&mut ws, ECHO_TIMEOUT).await,
            "frame-omega"
        );

        tokio::time::timeout(TEARDOWN_TIMEOUT, ws.close(None))
            .await
            .expect("close timed out")
            .expect("close failed");

        drop(ws);

        let _ = sender;
        conn_task.abort();

        proxy.await_idle(TEARDOWN_TIMEOUT).await;
    }

    // Production 403 root-cause test (coder/websocket Accept origin-vs-Host
    // check in Gitea): the h2 extended CONNECT carries :test.local as
    // :authority (browsers send no `host` header on h2, and hyper's h2 server
    // does not surface :authority as a URI authority for CONNECT streams), so
    // the proxy must fall back to the routed site host for the upstream Host
    // header — NOT the upstream 127.0.0.1:<port>, which would fail Gitea's
    // origin check (`request Origin "test.local" is not authorized for Host
    // "127.0.0.1:<port>"`).
    #[tokio::test]
    async fn h2_extended_connect_forwards_routed_host_header_for_origin_check() {
        let capture = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = capture.local_addr().unwrap().port();
        let capture_task = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut stream, _) = capture.accept().await.unwrap();
            let mut head = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).await.unwrap();
                head.extend_from_slice(&buf[..n]);
                if head.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let captured = String::from_utf8_lossy(&head).to_ascii_lowercase();
            stream
                .write_all(
                    b"HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\n\
                      connection: upgrade\r\nsec-websocket-accept: HSmrc0sMlYUkAGmm5OPpG2HaGWk=\r\n\r\n",
                )
                .await
                .unwrap();
            let _ = stream.flush().await;
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            captured
        });

        let proxy = spawn_ws_proxy(
            &format!("127.0.0.1:{upstream_port}"),
            true,
            8,
        )
        .await;

        let tls_stream = tls_harness::connect_tls_with_alpn(proxy.addr, Some(b"h2")).await;
        assert_eq!(
            tls_stream.get_ref().1.alpn_protocol(),
            Some(&b"h2"[..]),
            "test requires a real h2 connection"
        );

        let (mut sender, conn) = h2::client::handshake(tls_stream)
            .await
            .expect("h2 handshake");
        let conn_task = tokio::spawn(async move {
            let _ = conn.await;
        });

        let mut req = hyper::http::Request::builder()
            .method("CONNECT")
            .uri("https://test.local/-/ws")
            .header("origin", "https://test.local")
            .body(())
            .unwrap();
        req.extensions_mut()
            .insert(h2::ext::Protocol::from_static("websocket"));

        let (resp, _send_stream) = sender
            .send_request(req, false)
            .expect("send extended CONNECT");
        let response = tokio::time::timeout(Duration::from_secs(5), resp)
            .await
            .expect("extended CONNECT response timed out")
            .expect("h2 stream error");
        assert_eq!(
            response.status(),
            axum::http::StatusCode::OK,
            "claim path must relay the upstream 101 as a bare h2 200"
        );

        let captured_head = tokio::time::timeout(Duration::from_secs(5), capture_task)
            .await
            .expect("capture timed out")
            .expect("capture task failed");

        let _ = sender;
        conn_task.abort();
        proxy.await_idle(TEARDOWN_TIMEOUT).await;

        assert!(
            captured_head.starts_with("get /-/ws http/1.1"),
            "upgrade upstream request must be origin-form; an absolute-form \
             request line makes Go set req.Host from the URI authority, got:\n{captured_head}"
        );
        assert!(
            captured_head.contains("host: test.local"),
            "upstream must receive the routed site host as Host (Gitea's \
             coder/websocket Accept compares Origin against it), got:\n{captured_head}"
        );
        assert!(
            !captured_head.contains(&format!("host: 127.0.0.1:{upstream_port}")),
            "upstream must never receive its own authority as Host, got:\n{captured_head}"
        );
    }

    // Same origin-vs-Host guarantee for the h1 (RFC 6455) claim path —
    // browser clients that negotiate h1 send Origin, and Gitea rejects the
    // handshake unless the routed Host arrives (and not the upstream's own
    // authority via an absolute-form request line).
    #[tokio::test]
    async fn h1_upgrade_forwards_routed_host_header_for_origin_check() {
        let capture = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = capture.local_addr().unwrap().port();
        let capture_task = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut stream, _) = capture.accept().await.unwrap();
            let mut head = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).await.unwrap();
                head.extend_from_slice(&buf[..n]);
                if head.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let captured = String::from_utf8_lossy(&head).to_ascii_lowercase();
            stream
                .write_all(
                    b"HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\n\
                      connection: upgrade\r\nsec-websocket-accept: HSmrc0sMlYUkAGmm5OPpG2HaGWk=\r\n\r\n",
                )
                .await
                .unwrap();
            let _ = stream.flush().await;
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            captured
        });

        let proxy = spawn_ws_proxy(
            &format!("127.0.0.1:{upstream_port}"),
            true,
            8,
        )
        .await;

        let mut tls_stream = tls_harness::connect_tls(proxy.addr).await;
        use tokio::io::AsyncWriteExt;
        let request = b"GET /-/ws HTTP/1.1\r\nhost: test.local\r\n\
             origin: https://test.local\r\n\
             upgrade: websocket\r\nconnection: Upgrade\r\n\
             sec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             sec-websocket-version: 13\r\n\r\n";
        tls_stream.write_all(request).await.unwrap();
        let response = tls_harness::read_http_response(&mut tls_stream).await;
        assert!(
            response.starts_with("HTTP/1.1 101"),
            "expected 101 from proxy, got:\n{response}"
        );

        drop(tls_stream);
        proxy.await_idle(TEARDOWN_TIMEOUT).await;

        let captured_head = tokio::time::timeout(Duration::from_secs(5), capture_task)
            .await
            .expect("capture timed out")
            .expect("capture task failed");

        assert!(
            captured_head.starts_with("get /-/ws http/1.1"),
            "upgrade upstream request must be origin-form; an absolute-form \
             request line makes Go set req.Host from the URI authority, got:\n{captured_head}"
        );
        assert!(
            captured_head.contains("host: test.local"),
            "upstream must receive the routed site host as Host, got:\n{captured_head}"
        );
        assert!(
            !captured_head.contains(&format!("host: 127.0.0.1:{upstream_port}")),
            "upstream must never receive its own authority as Host, got:\n{captured_head}"
        );
    }

    // C2 fallback refusal (fast + clean, review #011 S1.4): with the claim
    // path claimed but the upstream dead, the extended CONNECT must resolve
    // quickly with 502 — never a hang.
    #[tokio::test]
    async fn h2_extended_connect_websocket_to_dead_upstream_resolves_fast_with_502() {
        let proxy = spawn_ws_proxy(&format!("127.0.0.1:{DEAD_UPSTREAM_PORT}"), true, 8).await;

        let tls_stream = tls_harness::connect_tls_with_alpn(proxy.addr, Some(b"h2")).await;
        assert_eq!(
            tls_stream.get_ref().1.alpn_protocol(),
            Some(&b"h2"[..]),
            "test requires a real h2 connection"
        );

        let (mut sender, conn) = h2::client::handshake(tls_stream)
            .await
            .expect("h2 handshake");
        tokio::spawn(async move {
            let _ = conn.await;
        });

        let mut req = hyper::http::Request::builder()
            .method("CONNECT")
            .uri("https://test.local/-/ws")
            .body(())
            .unwrap();
        req.extensions_mut()
            .insert(h2::ext::Protocol::from_static("websocket"));

        let start = std::time::Instant::now();
        let (resp, _send_stream) = sender
            .send_request(req, false)
            .expect("send extended CONNECT");
        let response = tokio::time::timeout(Duration::from_secs(3), resp)
            .await
            .expect("extended CONNECT must not hang; upstream failure must resolve fast");
        let response = response.expect("h2 stream error");
        let elapsed = start.elapsed();

        assert_eq!(
            response.status(),
            axum::http::StatusCode::BAD_GATEWAY,
            "claimed extended CONNECT with dead upstream must be 502"
        );
        assert!(elapsed < Duration::from_secs(3));
    }

    // C2 refusal for non-websocket protocols on the h2 path: extended CONNECT
    // carrying a protocol other than "websocket" must be refused fast (501).
    #[tokio::test]
    async fn h2_extended_connect_non_websocket_protocol_refused_fast_with_501() {
        let proxy = spawn_ws_proxy(&format!("127.0.0.1:{DEAD_UPSTREAM_PORT}"), true, 8).await;

        let tls_stream = tls_harness::connect_tls_with_alpn(proxy.addr, Some(b"h2")).await;
        assert_eq!(
            tls_stream.get_ref().1.alpn_protocol(),
            Some(&b"h2"[..]),
            "test requires a real h2 connection"
        );

        let (mut sender, conn) = h2::client::handshake(tls_stream)
            .await
            .expect("h2 handshake");
        tokio::spawn(async move {
            let _ = conn.await;
        });

        let mut req = hyper::http::Request::builder()
            .method("CONNECT")
            .uri("https://test.local/-/mqtt")
            .body(())
            .unwrap();
        req.extensions_mut()
            .insert(h2::ext::Protocol::from_static("mqtt"));

        let start = std::time::Instant::now();
        let (resp, _send_stream) = sender
            .send_request(req, true)
            .expect("send extended CONNECT");
        let response = tokio::time::timeout(Duration::from_secs(3), resp)
            .await
            .expect("extended CONNECT must not hang");
        let response = response.expect("h2 stream error");
        let elapsed = start.elapsed();

        assert_eq!(
            response.status(),
            axum::http::StatusCode::NOT_IMPLEMENTED,
            "expected the fast 501 refusal for a non-websocket :protocol"
        );
        assert!(elapsed < Duration::from_secs(3));
        let _ = sender;
    }
}
