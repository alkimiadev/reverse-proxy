use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use anyhow::Context;
use arc_swap::ArcSwap;
use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderName, HeaderValue, Request, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Router;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use std::sync::Arc as StdArc;
use tracing::{info, warn};

use crate::config::dynamic_config::DynamicConfig;
use crate::log_request;
use crate::log_upstream_error;
use crate::proxy::error::ProxyError;
use crate::proxy::headers::{inject_proxy_headers, remove_hop_by_hop};
use crate::proxy::upgrade::{self, UpgradeIntent};
use crate::proxy::upgrade_h1::{self, UpgradeHandshake, UpgradeHandshakeFailure};
use crate::server::SpliceTracker;

pub struct ProxyState {
    pub config: Arc<ArcSwap<DynamicConfig>>,
    pub http_client: Client<HttpConnector, Body>,
    pub https_client: Client<hyper_rustls::HttpsConnector<HttpConnector>, Body>,
    pub client_tls_config: StdArc<rustls::ClientConfig>,
    pub ws_refusal_coalescer: upgrade::RefusalWarnCoalescer,
}

async fn proxy_handler(
    ConnectInfo(remote_addr): ConnectInfo<SocketAddr>,
    State(state): State<Arc<ProxyState>>,
    mut req: Request<Body>,
) -> Response {
    let start = Instant::now();

    let client_ip = remote_addr.ip().to_string();
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let host = req
        .headers()
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| req.uri().host())
        .unwrap_or_default();

    let host = if host.is_empty() {
        return ProxyError::MissingHost.into_response();
    } else {
        host.to_owned()
    };

    let config = state.config.load();
    let site = match config.lookup(&host) {
        Some(s) => s.clone(),
        None => return ProxyError::UnknownHost.into_response(),
    };

    let host_owned = host.to_string();
    let mut upgrade_intent: UpgradeIntent =
        upgrade::detect_upgrade_intent(req.method(), req.headers());
    let h2_protocol: Option<String> = req
        .extensions()
        .get::<hyper::ext::Protocol>()
        .map(|p| p.as_str().to_string());
    if h2_protocol.is_some() {
        upgrade_intent.extended_connect = true;
    }
    req.extensions_mut().insert(upgrade_intent.clone());

    let upstream_scheme = site.upstream_scheme.clone();
    let upstream = site.upstream.clone();
    let upstream_addr = format!("{}://{}", upstream_scheme, upstream);

    if site.enable_websockets && upgrade_intent.is_upgrade_shaped() {
        if upgrade_intent.h1_upgrade_claimable() {
            return claim_h1_upgrade(
                &state,
                remote_addr,
                &client_ip,
                &host_owned,
                &method,
                &path,
                &upstream,
                &upstream_addr,
                start,
                &site,
                req,
                &upgrade_intent,
            )
            .await;
        }

        if method == axum::http::Method::CONNECT
            && h2_protocol
                .as_deref()
                .map(|p| p.eq_ignore_ascii_case("websocket"))
                .unwrap_or(false)
        {
            return claim_h2_upgrade(
                &state,
                remote_addr,
                &client_ip,
                &host_owned,
                &method,
                &path,
                &upstream,
                &upstream_addr,
                start,
                &site,
                req,
            )
            .await;
        }

        let status = upgrade_intent.refusal_status();
        if state
            .ws_refusal_coalescer
            .should_warn(&host, &path, Instant::now())
        {
            warn!(
                prefix = "UPGRADE_REFUSED",
                client_ip = %client_ip,
                host = %host,
                method = %method,
                path = %path,
                status = %status.as_u16(),
                "websocket upgrade refused (not supported)"
            );
        }
        let duration_ms = start.elapsed().as_millis() as u64;
        log_request!(
            &client_ip,
            &host_owned,
            &method,
            &path,
            status.as_u16(),
            &upstream,
            duration_ms
        );
        return upgrade::refuse_upgrade(upgrade_intent);
    }

    inject_proxy_headers(req.headers_mut(), remote_addr);
    remove_hop_by_hop(req.headers_mut());
    let upstream_uri = match build_upstream_uri(&upstream_scheme, &upstream, req.uri()) {
        Ok(uri) => uri,
        Err(()) => {
            log_upstream_error!(&host_owned, &upstream_addr, "malformed upstream URI");
            let duration_ms = start.elapsed().as_millis() as u64;
            log_request!(
                &client_ip,
                &host_owned,
                &method,
                &path,
                502u16,
                &upstream,
                duration_ms
            );
            return StatusCode::BAD_GATEWAY.into_response();
        }
    };

    let upstream_req = match build_upstream_request(req, &upstream_uri) {
        Ok(r) => r,
        Err(e) => {
            warn!(error = %e, "failed to build upstream request");
            log_upstream_error!(&host_owned, &upstream_addr, &format!("{}", e));
            let duration_ms = start.elapsed().as_millis() as u64;
            log_request!(
                &client_ip,
                &host_owned,
                &method,
                &path,
                502u16,
                &upstream,
                duration_ms
            );
            return StatusCode::BAD_GATEWAY.into_response();
        }
    };

    let connect_timeout = Duration::from_secs(site.upstream_connect_timeout_secs);
    let request_timeout = Duration::from_secs(site.upstream_request_timeout_secs);

    let result = if upstream_scheme == "https" {
        tokio::time::timeout(request_timeout, async {
            tokio::time::timeout(connect_timeout, state.https_client.request(upstream_req)).await
        })
        .await
    } else {
        tokio::time::timeout(request_timeout, async {
            tokio::time::timeout(connect_timeout, state.http_client.request(upstream_req)).await
        })
        .await
    };

    match result {
        Ok(Ok(Ok(upstream_resp))) => {
            let status = upstream_resp.status().as_u16();
            let duration_ms = start.elapsed().as_millis() as u64;
            log_request!(
                &client_ip,
                &host_owned,
                &method,
                &path,
                status,
                &upstream,
                duration_ms
            );
            let (mut parts, body) = upstream_resp.into_parts();
            remove_hop_by_hop(&mut parts.headers);
            // The upstream Server header is intentionally removed. As a security-focused
            // reverse proxy, we hide upstream server identity as a defense-in-depth measure.
            // The proxy does not add its own Server header either. See W8 in review #002.
            parts.headers.remove("server");
            let body = Body::new(body);
            Response::from_parts(parts, body)
        }
        Ok(Ok(Err(e))) => {
            let duration_ms = start.elapsed().as_millis() as u64;
            if e.is_connect() {
                log_upstream_error!(&host_owned, &upstream_addr, &format!("{}", e));
                let resp = ProxyError::UpstreamConnection(e).into_response();
                log_request!(
                    &client_ip,
                    &host_owned,
                    &method,
                    &path,
                    502u16,
                    &upstream,
                    duration_ms
                );
                resp
            } else {
                log_upstream_error!(&host_owned, &upstream_addr, "bad gateway");
                let resp = ProxyError::BadGateway {
                    host: host_owned.clone(),
                    upstream: upstream_addr.clone(),
                }
                .into_response();
                log_request!(
                    &client_ip,
                    &host_owned,
                    &method,
                    &path,
                    502u16,
                    &upstream,
                    duration_ms
                );
                resp
            }
        }
        Ok(Err(_)) => {
            let duration_ms = start.elapsed().as_millis() as u64;
            log_upstream_error!(&host_owned, &upstream_addr, "upstream connect timeout");
            let resp = ProxyError::UpstreamTimeout.into_response();
            log_request!(
                &client_ip,
                &host_owned,
                &method,
                &path,
                504u16,
                &upstream,
                duration_ms
            );
            resp
        }
        Err(_) => {
            let duration_ms = start.elapsed().as_millis() as u64;
            log_upstream_error!(&host_owned, &upstream_addr, "upstream timeout");
            let resp = ProxyError::UpstreamTimeout.into_response();
            log_request!(
                &client_ip,
                &host_owned,
                &method,
                &path,
                504u16,
                &upstream,
                duration_ms
            );
            resp
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn claim_h1_upgrade(
    state: &Arc<ProxyState>,
    remote_addr: SocketAddr,
    client_ip: &str,
    host_owned: &str,
    method: &axum::http::Method,
    path: &str,
    upstream: &str,
    upstream_addr: &str,
    start: Instant,
    site: &crate::config::dynamic_config::SiteConfig,
    mut req: Request<Body>,
    intent: &UpgradeIntent,
) -> Response {
    let connect_timeout = Duration::from_secs(site.upstream_connect_timeout_secs);
    let request_timeout = Duration::from_secs(site.upstream_request_timeout_secs);

    let client_upgrade = hyper::upgrade::on(&mut req);
    let splices = req
        .extensions()
        .get::<StdArc<SpliceTracker>>()
        .cloned();

    inject_proxy_headers(req.headers_mut(), remote_addr);
    remove_hop_by_hop(req.headers_mut());

    let mut upstream_req = match build_upgrade_upstream_request(
        upstream,
        upstream_addr,
        host_owned,
        client_ip,
        method,
        path,
        start,
        req,
    ) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    if let Some(token) = intent.upgrade_token.as_deref() {
        upgrade_h1::reinject_upgrade_headers(&mut upstream_req, token);
    }

    let result = upgrade_h1::negotiate_h1_upgrade(
        &site.upstream_scheme,
        &site.upstream,
        upstream_req,
        state.client_tls_config.clone(),
        connect_timeout,
        request_timeout,
    )
    .await;

    match result {
        Ok(UpgradeHandshake::Switched {
            response_parts,
            upstream_upgrade,
        }) => {
            let duration_ms = start.elapsed().as_millis() as u64;
            log_request!(client_ip, host_owned, method, path, 101u16, upstream, duration_ms);
            let guard = splices.map(|tracker| tracker.register());
            spawn_upgrade_splice(
                client_upgrade,
                upstream_upgrade,
                guard,
                site.upstream.clone(),
                client_ip.to_string(),
                host_owned.to_string(),
            );
            Response::from_parts(
                upgrade_h1::apply_101_head_relay(response_parts),
                Body::empty(),
            )
        }
        Ok(UpgradeHandshake::Forward { response }) => relay_upstream_non_upgrade_response(
            response,
            client_ip,
            host_owned,
            method,
            path,
            upstream,
            start,
        ),
        Err(failure) => upgrade_failure_response(
            failure,
            client_ip,
            host_owned,
            method,
            path,
            upstream,
            upstream_addr,
            start,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
async fn claim_h2_upgrade(
    state: &Arc<ProxyState>,
    remote_addr: SocketAddr,
    client_ip: &str,
    host_owned: &str,
    method: &axum::http::Method,
    path: &str,
    upstream: &str,
    upstream_addr: &str,
    start: Instant,
    site: &crate::config::dynamic_config::SiteConfig,
    mut req: Request<Body>,
) -> Response {
    let connect_timeout = Duration::from_secs(site.upstream_connect_timeout_secs);
    let request_timeout = Duration::from_secs(site.upstream_request_timeout_secs);

    let client_upgrade = hyper::upgrade::on(&mut req);
    let splices = req
        .extensions()
        .get::<StdArc<SpliceTracker>>()
        .cloned();

    inject_proxy_headers(req.headers_mut(), remote_addr);
    remove_hop_by_hop(req.headers_mut());

    let mut upstream_req = match build_upgrade_upstream_request(
        upstream,
        upstream_addr,
        host_owned,
        client_ip,
        method,
        path,
        start,
        req,
    ) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    *upstream_req.method_mut() = axum::http::Method::GET;
    upgrade_h1::reinject_upgrade_headers(&mut upstream_req, "websocket");
    upgrade_h1::synthesize_ws_handshake_fields_if_missing(&mut upstream_req);

    let result = upgrade_h1::negotiate_h1_upgrade(
        &site.upstream_scheme,
        &site.upstream,
        upstream_req,
        state.client_tls_config.clone(),
        connect_timeout,
        request_timeout,
    )
    .await;

    match result {
        Ok(UpgradeHandshake::Switched {
            upstream_upgrade,
            ..
        }) => {
            let duration_ms = start.elapsed().as_millis() as u64;
            log_request!(client_ip, host_owned, method, path, 200u16, upstream, duration_ms);
            let guard = splices.map(|tracker| tracker.register());
            spawn_upgrade_splice(
                client_upgrade,
                upstream_upgrade,
                guard,
                site.upstream.clone(),
                client_ip.to_string(),
                host_owned.to_string(),
            );
            Response::builder()
                .status(StatusCode::OK)
                .body(Body::empty())
                .unwrap()
        }
        Ok(UpgradeHandshake::Forward { response }) => relay_upstream_non_upgrade_response(
            response,
            client_ip,
            host_owned,
            method,
            path,
            upstream,
            start,
        ),
        Err(failure) => upgrade_failure_response(
            failure,
            client_ip,
            host_owned,
            method,
            path,
            upstream,
            upstream_addr,
            start,
        ),
    }
}

fn spawn_upgrade_splice(
    client_upgrade: hyper::upgrade::OnUpgrade,
    upstream_upgrade: hyper::upgrade::OnUpgrade,
    guard: Option<crate::server::SpliceGuard>,
    upstream: String,
    client_ip: String,
    host: String,
) {
    tokio::spawn(async move {
        let _guard = guard;
        match (client_upgrade.await, upstream_upgrade.await) {
            (Ok(client_stream), Ok(upstream_stream)) => {
                match upgrade_h1::splice_upgraded_streams(client_stream, upstream_stream).await {
                    Ok((to_upstream, to_client)) => {
                        info!(
                            upstream = %upstream,
                            bytes_to_upstream = to_upstream,
                            bytes_to_client = to_client,
                            "upgraded connection splice closed cleanly"
                        );
                    }
                    Err(e) => {
                        warn!(
                            upstream = %upstream,
                            client_ip = %client_ip,
                            host = %host,
                            error = %e,
                            "upgraded connection splice ended with error; both ends closed"
                        );
                    }
                }
            }
            (Err(e), _) | (_, Err(e)) => {
                warn!(
                    upstream = %upstream,
                    client_ip = %client_ip,
                    host = %host,
                    error = %e,
                    "upgraded connection handshake failed; upstream disconnected"
                );
                log_upstream_error!(&host, &upstream, "upgrade handshake failed");
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn build_upgrade_upstream_request(
    upstream: &str,
    upstream_addr: &str,
    host_owned: &str,
    client_ip: &str,
    method: &axum::http::Method,
    path: &str,
    start: Instant,
    req: Request<Body>,
) -> Result<Request<Body>, Response> {
    // Origin-form target: hyper would serialize an absolute-form URI as
    // `GET http://127.0.0.1:3000/-/ws HTTP/1.1`, and Go's http.ReadRequest
    // sets req.Host = URL.Host for absolute-form requests, overriding the
    // explicit Host header on the wire. Backends that compare the request
    // Host (e.g. Gitea's coder/websocket Accept origin check) would then see
    // the upstream authority instead of the routed site host.
    let upstream_uri = match build_origin_form_upstream_uri(req.uri()) {
        Ok(uri) => uri,
        Err(()) => {
            log_upstream_error!(host_owned, upstream_addr, "malformed upstream URI");
            let duration_ms = start.elapsed().as_millis() as u64;
            log_request!(client_ip, host_owned, method, path, 502u16, upstream, duration_ms);
            return Err(StatusCode::BAD_GATEWAY.into_response());
        }
    };

    build_upstream_request(req, &upstream_uri).map_err(|e| {
        warn!(error = %e, "failed to build upstream upgrade request");
        log_upstream_error!(host_owned, upstream_addr, &format!("{}", e));
        let duration_ms = start.elapsed().as_millis() as u64;
        log_request!(client_ip, host_owned, method, path, 502u16, upstream, duration_ms);
        StatusCode::BAD_GATEWAY.into_response()
    })
}

#[allow(clippy::too_many_arguments)]
fn relay_upstream_non_upgrade_response(
    response: hyper::Response<hyper::body::Incoming>,
    client_ip: &str,
    host_owned: &str,
    method: &axum::http::Method,
    path: &str,
    upstream: &str,
    start: Instant,
) -> Response {
    let (mut parts, body) = response.into_parts();
    let status = parts.status.as_u16();
    remove_hop_by_hop(&mut parts.headers);
    parts.headers.remove("server");
    let duration_ms = start.elapsed().as_millis() as u64;
    log_request!(client_ip, host_owned, method, path, status, upstream, duration_ms);
    Response::from_parts(parts, Body::new(body))
}

#[allow(clippy::too_many_arguments)]
fn upgrade_failure_response(
    failure: UpgradeHandshakeFailure,
    client_ip: &str,
    host_owned: &str,
    method: &axum::http::Method,
    path: &str,
    upstream: &str,
    upstream_addr: &str,
    start: Instant,
) -> Response {
    let duration_ms = start.elapsed().as_millis() as u64;
    let timeout = failure.is_timeout();
    log_upstream_error!(host_owned, upstream_addr, failure.error_description());
    if timeout {
        log_request!(client_ip, host_owned, method, path, 504u16, upstream, duration_ms);
        return ProxyError::UpstreamTimeout.into_response();
    }
    log_request!(client_ip, host_owned, method, path, 502u16, upstream, duration_ms);
    ProxyError::BadGateway {
        host: host_owned.to_string(),
        upstream: upstream_addr.to_string(),
    }
    .into_response()
}

fn build_upstream_uri(scheme: &str, upstream: &str, original_uri: &Uri) -> Result<Uri, ()> {
    let path = original_uri.path();
    let query = original_uri
        .query()
        .map(|q| format!("?{}", q))
        .unwrap_or_default();
    let uri_string = format!("{}://{}{}{}", scheme, upstream, path, query);
    uri_string.parse::<Uri>().map_err(|e| {
        warn!(error = %e, uri = %uri_string, "failed to parse upstream URI");
    })
}

fn build_origin_form_upstream_uri(req_uri: &Uri) -> Result<Uri, ()> {
    let path = if req_uri.path().is_empty() {
        "/"
    } else {
        req_uri.path()
    };
    let query = req_uri
        .query()
        .map(|q| format!("?{}", q))
        .unwrap_or_default();
    format!("{}{}", path, query)
        .parse::<Uri>()
        .map_err(|e| warn!(error = %e, "failed to parse origin-form upstream URI"))
}

fn build_upstream_request(req: Request<Body>, upstream_uri: &Uri) -> anyhow::Result<Request<Body>> {
    let mut req = req;
    let mut builder = Request::builder()
        .method(req.method().clone())
        .uri(upstream_uri.clone());

    // The forwarded Host header must be the host the client used (e.g.
    // "git.alk.dev"), not the upstream authority (e.g. "127.0.0.1:3000"),
    // otherwise backends like Gitea generate wrong absolute URLs.
    //
    // RFC 9113 §8.3.1: in HTTP/2 the client's host lives in the `:authority`
    // pseudo-header, which hyper surfaces as the request URI's authority; no
    // literal `host` header exists. For HTTP/1.1 the request URI is
    // origin-form (no authority) and the client's `host` header is the
    // authority. When both are present, the URI authority wins so a stale or
    // spoofed `host` header cannot override the routed host.
    let host_header: Option<HeaderValue> = if let Some(authority) = req.uri().authority() {
        let value = match authority.port_u16() {
            Some(port) => format!("{}:{}", authority.host(), port),
            None => authority.host().to_string(),
        };
        Some(HeaderValue::from_str(&value).map_err(|e| {
            anyhow::anyhow!("client authority {:?} is not a valid Host header: {}", value, e)
        })?)
    } else {
        req.headers().get(axum::http::header::HOST).cloned()
    };
    req.headers_mut().remove(HeaderName::from_static("host"));

    for (name, value) in req.headers().iter() {
        builder = builder.header(name.as_str(), value);
    }

    if let Some(host) = host_header {
        builder = builder.header(HeaderName::from_static("host"), host);
    }

    builder.body(req.into_body()).map_err(Into::into)
}

const CONNECT_TIMEOUT_CEILING_SECS: u64 = 30;
const POOL_MAX_IDLE_PER_HOST: usize = 10;

pub fn create_http_client() -> Client<HttpConnector, Body> {
    let mut connector = HttpConnector::new();
    connector.set_connect_timeout(Some(Duration::from_secs(CONNECT_TIMEOUT_CEILING_SECS)));
    Client::builder(TokioExecutor::new())
        .pool_idle_timeout(Duration::from_secs(90))
        .pool_max_idle_per_host(POOL_MAX_IDLE_PER_HOST)
        .build(connector)
}

pub fn create_https_client(
    client_tls_config: StdArc<rustls::ClientConfig>,
) -> anyhow::Result<Client<hyper_rustls::HttpsConnector<HttpConnector>, Body>> {
    let mut http_connector = HttpConnector::new();
    http_connector.set_connect_timeout(Some(Duration::from_secs(CONNECT_TIMEOUT_CEILING_SECS)));
    http_connector.enforce_http(false);

    let https_connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config((*client_tls_config).clone())
        .https_or_http()
        .enable_http1()
        .wrap_connector(http_connector);

    Ok(Client::builder(TokioExecutor::new())
        .pool_idle_timeout(Duration::from_secs(90))
        .pool_max_idle_per_host(POOL_MAX_IDLE_PER_HOST)
        .build(https_connector))
}

pub fn create_client_tls_config() -> anyhow::Result<StdArc<rustls::ClientConfig>> {
    let tls_config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .context("failed to set client TLS protocol versions")?
        .with_root_certificates(root_certs())
        .with_no_client_auth();
    Ok(StdArc::new(tls_config))
}

fn root_certs() -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    let result = rustls_native_certs::load_native_certs();
    for cert in result.certs {
        roots.add(cert).ok();
    }
    let cert_count = roots.len();
    let error_count = result.errors.len();
    if cert_count == 0 {
        warn!(
            certs_loaded = cert_count,
            errors = error_count,
            "no system root certificates loaded — HTTPS upstream connections will fail"
        );
    } else {
        info!(
            certs_loaded = cert_count,
            errors = error_count,
            "loaded system root certificates"
        );
    }
    for err in &result.errors {
        warn!(error = %err, "failed to load native certificate");
    }
    roots
}

pub fn proxy_router(state: Arc<ProxyState>) -> Router {
    Router::new().fallback(proxy_handler).with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::dynamic_config::{BodyConfig, DynamicConfig, RateLimitConfig};
    use crate::config::SiteConfig;
    use axum::body::Body;
    use axum::http::Request;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use tower::ServiceExt;

    fn make_proxy_state(sites: Vec<SiteConfig>) -> Arc<ProxyState> {
        Arc::new(ProxyState {
            config: Arc::new(ArcSwap::from_pointee(DynamicConfig::from_sites(
                sites,
                RateLimitConfig {
                    requests_per_second: 10,
                    burst: 20,
                },
                BodyConfig {
                    limit_bytes: 104857600,
                },
            ))),
            http_client: create_http_client(),
            https_client: create_https_client(
                create_client_tls_config().expect("failed to build client TLS config"),
            )
            .expect("failed to build HTTPS client"),
            client_tls_config: create_client_tls_config().expect("failed to build client TLS config"),
            ws_refusal_coalescer: upgrade::RefusalWarnCoalescer::default(),
        })
    }

    fn make_request_with_connect_info(
        method: &str,
        uri: &str,
        host: Option<&str>,
        remote_addr: SocketAddr,
    ) -> Request<Body> {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(h) = host {
            builder = builder.header("Host", h);
        }
        let mut req = builder.body(Body::empty()).unwrap();
        req.extensions_mut().insert(ConnectInfo(remote_addr));
        req
    }

    #[tokio::test]
    async fn missing_host_returns_400() {
        let state = make_proxy_state(vec![SiteConfig {
            host: "example.com".to_string(),
            upstream: "127.0.0.1:8080".to_string(),
            ..Default::default()
        }]);
        let router = proxy_router(state);
        let req = make_request_with_connect_info(
            "GET",
            "/some/path",
            None,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 12345),
        );
        let resp = router.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn unknown_host_returns_404() {
        let state = make_proxy_state(vec![SiteConfig {
            host: "example.com".to_string(),
            upstream: "127.0.0.1:8080".to_string(),
            ..Default::default()
        }]);
        let router = proxy_router(state);
        let req = make_request_with_connect_info(
            "GET",
            "/some/path",
            Some("unknown.host"),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 12345),
        );
        let resp = router.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    fn make_upgrade_site(enable_websockets: bool) -> SiteConfig {
        SiteConfig {
            host: "example.com".to_string(),
            upstream: "127.0.0.1:8080".to_string(),
            enable_websockets,
            ..Default::default()
        }
    }

    fn upgrade_request(
        method: &str,
        uri: &str,
        headers: &[(&'static str, &'static str)],
    ) -> Request<Body> {
        let mut builder = Request::builder().method(method).uri(uri);
        builder = builder.header("host", "example.com");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let mut req = builder.body(Body::empty()).unwrap();
        req.extensions_mut().insert(ConnectInfo(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
            12345,
        )));
        req
    }

    #[tokio::test]
    async fn upgrade_request_claimed_when_websockets_enabled_reaches_dead_upstream_502() {
        let state = make_proxy_state(vec![make_upgrade_site(true)]);
        let req = upgrade_request(
            "GET",
            "/-/ws",
            &[("connection", "upgrade"), ("upgrade", "websocket")],
        );
        let resp = proxy_router(state).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn connect_request_refused_with_405_when_websockets_enabled() {
        let state = make_proxy_state(vec![make_upgrade_site(true)]);
        let req = upgrade_request("CONNECT", "/-/ws", &[]);
        let resp = proxy_router(state).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn h2_extended_connect_websocket_is_claimed_when_websockets_enabled() {
        let state = make_proxy_state(vec![make_upgrade_site(true)]);
        let mut req = upgrade_request("CONNECT", "/-/ws", &[]);
        req.extensions_mut()
            .insert(hyper::ext::Protocol::from_static("websocket"));
        let resp = proxy_router(state).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn h2_extended_connect_non_websocket_protocol_refused_with_501() {
        let state = make_proxy_state(vec![make_upgrade_site(true)]);
        let mut req = upgrade_request("CONNECT", "/-/ws", &[]);
        req.extensions_mut()
            .insert(hyper::ext::Protocol::from_static("mqtt"));
        let resp = proxy_router(state).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED);
    }

    #[tokio::test]
    async fn upgrade_request_forwarded_as_today_when_websockets_disabled() {
        let state = make_proxy_state(vec![make_upgrade_site(false)]);
        let req = upgrade_request(
            "GET",
            "/-/ws",
            &[("connection", "upgrade"), ("upgrade", "websocket")],
        );
        let resp = proxy_router(state).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn connect_request_forwarded_as_today_when_websockets_disabled() {
        let state = make_proxy_state(vec![make_upgrade_site(false)]);
        let req = upgrade_request("CONNECT", "/-/ws", &[]);
        let resp = proxy_router(state).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn upgrade_intent_extension_available_to_handler_path() {
        let state = make_proxy_state(vec![make_upgrade_site(false)]);
        let req = upgrade_request(
            "GET",
            "/some/path",
            &[("connection", "upgrade"), ("upgrade", "websocket")],
        );
        let router = proxy_router(state);
        let mut req = req;
        let intent = crate::proxy::upgrade::detect_upgrade_intent(
            req.method(),
            req.headers(),
        );
        assert!(intent.is_upgrade_shaped());
        assert!(intent.wants_upgrade);
        req.extensions_mut().insert(intent);
        let resp = router.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn consecutive_h1_upgrade_claims_to_dead_upstream_all_answered_without_hang() {
        let state = make_proxy_state(vec![make_upgrade_site(true)]);
        let router = proxy_router(state);
        for _ in 0..3 {
            let req = upgrade_request(
                "GET",
                "/-/ws",
                &[("connection", "upgrade"), ("upgrade", "websocket")],
            );
            let resp = router.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        }
    }

    async fn spawn_head_upstream(
        listener: tokio::net::TcpListener,
        response: &'static [u8],
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let mut head = Vec::new();
            loop {
                let n = stream.read(&mut buf).await.unwrap();
                head.extend_from_slice(&buf[..n]);
                if head.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            assert!(String::from_utf8_lossy(&head).contains("upgrade: websocket"));
            assert!(String::from_utf8_lossy(&head).contains("host: example.com"));
            stream.write_all(response).await.unwrap();
            stream.flush().await.unwrap();
        })
    }

    #[tokio::test]
    async fn toggle_on_upgrade_to_live_upstream_relays_101_head() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let upstream_task = spawn_head_upstream(
            listener,
            b"HTTP/1.1 101 Switching Protocols\r\nserver: gitea\r\n\
              upgrade: websocket\r\nconnection: Upgrade\r\n\
              sec-websocket-accept: HSmrc0sMlYUkAGmm5OPpG2HaGWk=\r\n\r\n",
        )
        .await;
        let state = make_proxy_state(vec![SiteConfig {
            host: "example.com".to_string(),
            upstream: format!("127.0.0.1:{}", port),
            enable_websockets: true,
            upstream_connect_timeout_secs: 5,
            ..Default::default()
        }]);
        let req = upgrade_request(
            "GET",
            "/-/ws",
            &[("connection", "upgrade"), ("upgrade", "websocket")],
        );
        let resp = proxy_router(state).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
        assert_eq!(
            resp.headers().get("sec-websocket-accept").unwrap(),
            "HSmrc0sMlYUkAGmm5OPpG2HaGWk="
        );
        assert_eq!(resp.headers().get("upgrade").unwrap(), "websocket");
        assert_eq!(resp.headers().get("connection").unwrap(), "Upgrade");
        assert!(resp.headers().get("server").is_none());
        drop(resp);
        upstream_task.await.unwrap();
    }

    #[tokio::test]
    async fn toggle_on_upgrade_non_101_forwarded_with_hop_by_hop_cleaned() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let upstream_task = spawn_head_upstream(
            listener,
            b"HTTP/1.1 426 Upgrade Required\r\nserver: gitea\r\n\
              connection: keep-alive\r\nkeep-alive: timeout=5\r\nx-reason: plain\r\n\
              transfer-encoding: chunked\r\n\r\n",
        )
        .await;

        let state = make_proxy_state(vec![SiteConfig {
            host: "example.com".to_string(),
            upstream: format!("127.0.0.1:{}", port),
            enable_websockets: true,
            upstream_connect_timeout_secs: 5,
            ..Default::default()
        }]);
        let req = upgrade_request(
            "GET",
            "/-/ws",
            &[("connection", "upgrade"), ("upgrade", "websocket")],
        );
        let resp = proxy_router(state).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), 426);
        assert!(resp.headers().get("connection").is_none());
        assert!(resp.headers().get("keep-alive").is_none());
        assert!(resp.headers().get("transfer-encoding").is_none());
        assert_eq!(resp.headers().get("x-reason").unwrap(), "plain");
        assert!(resp.headers().get("server").is_none());
        drop(resp);
        upstream_task.await.unwrap();
    }

    #[test]
    fn test_build_upstream_uri_with_query() {
        let uri: Uri = "/path?foo=bar".parse().unwrap();
        let result = build_upstream_uri("http", "127.0.0.1:8080", &uri).unwrap();
        assert_eq!(result.to_string(), "http://127.0.0.1:8080/path?foo=bar");
    }

    #[test]
    fn test_build_upstream_uri_without_query() {
        let uri: Uri = "/path".parse().unwrap();
        let result = build_upstream_uri("http", "127.0.0.1:8080", &uri).unwrap();
        assert_eq!(result.to_string(), "http://127.0.0.1:8080/path");
    }

    #[test]
    fn test_build_upstream_uri_https() {
        let uri: Uri = "/secure".parse().unwrap();
        let result = build_upstream_uri("https", "upstream.example.com", &uri).unwrap();
        assert_eq!(result.to_string(), "https://upstream.example.com/secure");
    }

    fn make_request(host_header: Option<&str>, uri: &str) -> Request<Body> {
        let mut builder = Request::builder().method("GET").uri(uri);
        if let Some(h) = host_header {
            builder = builder.header("host", h);
        }
        builder.body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn build_upstream_request_sets_host_from_upstream_uri() {
        let uri: Uri = "http://127.0.0.1:3000/".parse().unwrap();
        let req = make_request(None, "http://127.0.0.1:3000/");
        let upstream_req = build_upstream_request(req, &uri).unwrap();
        assert_eq!(upstream_req.headers().get("host").unwrap(), "127.0.0.1:3000");
    }

    #[tokio::test]
    async fn build_upstream_request_includes_authority_port_in_host() {
        let uri: Uri = "http://git.alk.dev:8443/".parse().unwrap();
        let req = make_request(None, "http://git.alk.dev:8443/");
        let upstream_req = build_upstream_request(req, &uri).unwrap();
        assert_eq!(upstream_req.headers().get("host").unwrap(), "git.alk.dev:8443");
    }

    #[tokio::test]
    async fn build_upstream_request_reconstructs_host_from_authority_for_h2() {
        let uri: Uri = "http://127.0.0.1:3000/".parse().unwrap();
        let req = make_request(None, "http://127.0.0.1:3000/");
        let upstream_req = build_upstream_request(req, &uri).unwrap();
        assert_eq!(upstream_req.headers().get("host").unwrap(), "127.0.0.1:3000");
    }

    #[tokio::test]
    async fn build_upstream_request_h2_authority_wins_over_stale_host_header() {
        let uri: Uri = "http://127.0.0.1:3000/".parse().unwrap();
        let req = make_request(Some("evil.example.com"), "http://127.0.0.1:3000/");
        let upstream_req = build_upstream_request(req, &uri).unwrap();
        assert_eq!(upstream_req.headers().get("host").unwrap(), "127.0.0.1:3000");
    }

    #[tokio::test]
    async fn build_upstream_request_omits_default_port_in_host() {
        let uri: Uri = "http://git.example.com/".parse().unwrap();
        let req = make_request(None, "http://git.example.com/");
        let upstream_req = build_upstream_request(req, &uri).unwrap();
        assert_eq!(upstream_req.headers().get("host").unwrap(), "git.example.com");
    }

    #[tokio::test]
    async fn build_upstream_request_brackets_ipv6_authority() {
        let uri: Uri = "http://[::1]:3000/".parse().unwrap();
        let req = make_request(None, "http://[::1]:3000/");
        let upstream_req = build_upstream_request(req, &uri).unwrap();
        assert_eq!(upstream_req.headers().get("host").unwrap(), "[::1]:3000");
    }

    #[tokio::test]
    async fn build_upstream_request_keeps_method_headers_and_body() {
        let uri: Uri = "http://127.0.0.1:3000/api".parse().unwrap();
        let req = Request::builder()
            .method("POST")
            .uri("http://127.0.0.1:3000/api")
            .header("x-custom", "yes")
            .body(Body::from("payload"))
            .unwrap();
        let upstream_req = build_upstream_request(req, &uri).unwrap();
        assert_eq!(upstream_req.method(), "POST");
        assert_eq!(upstream_req.uri().path(), "/api");
        assert_eq!(upstream_req.headers().get("x-custom").unwrap(), "yes");
        assert_eq!(
            http_body_util::BodyExt::collect(upstream_req.into_body())
                .await
                .unwrap()
                .to_bytes(),
            "payload"
        );
    }

    #[tokio::test]
    async fn build_upstream_request_h1_client_host_header_is_forwarded() {
        let uri: Uri = "/some/path".parse().unwrap();
        let req = make_request(Some("git.alk.dev"), "/some/path");
        let upstream_req = build_upstream_request(req, &uri).unwrap();
        assert_eq!(upstream_req.headers().get("host").unwrap(), "git.alk.dev");
    }
}
