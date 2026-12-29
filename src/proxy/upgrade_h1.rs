use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::header::{CONNECTION, UPGRADE};
use axum::http::{HeaderValue, Request, StatusCode, response::Parts as ResponseParts};
use hyper_util::rt::TokioIo;
use tokio_rustls::TlsConnector;

#[derive(Debug)]
pub enum UpgradeHandshake {
    Switched {
        response_parts: ResponseParts,
        upstream_upgrade: hyper::upgrade::OnUpgrade,
    },
    Forward {
        response: hyper::Response<hyper::body::Incoming>,
    },
}

impl UpgradeHandshake {
    pub fn upstream_status(&self) -> Option<u16> {
        match self {
            UpgradeHandshake::Switched { .. } => Some(StatusCode::SWITCHING_PROTOCOLS.as_u16()),
            UpgradeHandshake::Forward { response } => Some(response.status().as_u16()),
        }
    }
}

#[derive(Debug)]
pub enum UpgradeHandshakeFailure {
    ConnectTimeout,
    Connect(String),
    SendTimeout,
    Send(hyper::Error),
}

impl UpgradeHandshakeFailure {
    pub fn is_timeout(&self) -> bool {
        matches!(
            self,
            UpgradeHandshakeFailure::ConnectTimeout | UpgradeHandshakeFailure::SendTimeout
        )
    }

    pub fn error_description(&self) -> String {
        match self {
            UpgradeHandshakeFailure::ConnectTimeout => "connect timeout".to_string(),
            UpgradeHandshakeFailure::Connect(e) => e.clone(),
            UpgradeHandshakeFailure::SendTimeout => "handshake timeout".to_string(),
            UpgradeHandshakeFailure::Send(e) => e.to_string(),
        }
    }
}

pub fn reinject_upgrade_headers(req: &mut Request<Body>, upgrade_token: &str) {
    if let Ok(value) = HeaderValue::from_str(upgrade_token) {
        req.headers_mut().insert(UPGRADE, value);
    }
    req.headers_mut()
        .insert(CONNECTION, HeaderValue::from_static("upgrade"));
}

pub fn synthesize_ws_handshake_fields_if_missing(req: &mut Request<Body>) {
    use axum::http::header::HeaderName;
    use base64::Engine;
    use rand::RngCore;

    if req.headers().get("sec-websocket-key").is_none() {
        let mut nonce = [0u8; 16];
        rand::rng().fill_bytes(&mut nonce);
        let encoded = base64::engine::general_purpose::STANDARD.encode(nonce);
        if let Ok(value) = HeaderValue::from_str(&encoded) {
            req.headers_mut().insert(
                HeaderName::from_static("sec-websocket-key"),
                value,
            );
        }
    }

    if req.headers().get("sec-websocket-version").is_none() {
        req.headers_mut().insert(
            HeaderName::from_static("sec-websocket-version"),
            HeaderValue::from_static("13"),
        );
    }
}

pub fn apply_101_head_relay(mut parts: ResponseParts) -> ResponseParts {
    parts.headers.remove("server");
    parts.extensions.clear();
    parts
}

pub async fn splice_upgraded_streams(
    client: hyper::upgrade::Upgraded,
    upstream: hyper::upgrade::Upgraded,
) -> Result<(u64, u64), std::io::Error> {
    let mut client_io = TokioIo::new(client);
    let mut upstream_io = TokioIo::new(upstream);
    tokio::io::copy_bidirectional(&mut client_io, &mut upstream_io).await
}

pub async fn negotiate_h1_upgrade(
    upstream_scheme: &str,
    upstream: &str,
    upstream_req: Request<Body>,
    client_tls_config: Arc<rustls::ClientConfig>,
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<UpgradeHandshake, UpgradeHandshakeFailure> {
    let addr = match tokio::net::lookup_host(upstream).await {
        Ok(mut addrs) => match addrs.next() {
            Some(addr) => addr,
            None => {
                return Err(UpgradeHandshakeFailure::Connect(
                    "upstream resolved to no addresses".to_string(),
                ))
            }
        },
        Err(e) => return Err(UpgradeHandshakeFailure::Connect(e.to_string())),
    };

    let connect = tokio::time::timeout(connect_timeout, tokio::net::TcpStream::connect(addr));
    let tcp = match connect.await {
        Err(_) => return Err(UpgradeHandshakeFailure::ConnectTimeout),
        Ok(Err(e)) => return Err(UpgradeHandshakeFailure::Connect(e.to_string())),
        Ok(Ok(tcp)) => tcp,
    };

    if upstream_scheme == "https" {
        let host = upstream_host_part(upstream);
        let server_name = match rustls::pki_types::ServerName::try_from(host.to_string()) {
            Ok(name) => name,
            Err(e) => {
                return Err(UpgradeHandshakeFailure::Connect(format!(
                    "invalid upstream TLS name {:?}: {}",
                    host, e
                )))
            }
        };
        let tls_connect = TlsConnector::from(Arc::clone(&client_tls_config)).connect(server_name, tcp);
        let tls_stream = match tokio::time::timeout(connect_timeout, tls_connect).await {
            Err(_) => return Err(UpgradeHandshakeFailure::ConnectTimeout),
            Ok(Err(e)) => return Err(UpgradeHandshakeFailure::Connect(e.to_string())),
            Ok(Ok(tls_stream)) => tls_stream,
        };
        establish_upstream_connection(TokioIo::new(tls_stream), upstream_req, request_timeout).await
    } else {
        establish_upstream_connection(TokioIo::new(tcp), upstream_req, request_timeout).await
    }
}

async fn establish_upstream_connection<I>(
    io: I,
    upstream_req: Request<Body>,
    request_timeout: Duration,
) -> Result<UpgradeHandshake, UpgradeHandshakeFailure>
where
    I: hyper::rt::Read
        + hyper::rt::Write
        + Unpin
        + Send
        + 'static,
{
    let (mut sender, conn) = match hyper::client::conn::http1::handshake(io).await {
        Ok(parts) => parts,
        Err(e) => return Err(UpgradeHandshakeFailure::Connect(e.to_string())),
    };

    let conn_task = tokio::spawn(async move { conn.with_upgrades().await });

    let response = match tokio::time::timeout(request_timeout, sender.send_request(upstream_req))
        .await
    {
        Err(_) => {
            conn_task.abort();
            return Err(UpgradeHandshakeFailure::SendTimeout);
        }
        Ok(Err(e)) => {
            conn_task.abort();
            return Err(UpgradeHandshakeFailure::Send(e));
        }
        Ok(Ok(response)) => response,
    };

    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let mut response = response;
        let upstream_upgrade = hyper::upgrade::on(&mut response);
        let (response_parts, _body) = response.into_parts();
        Ok(UpgradeHandshake::Switched {
            response_parts,
            upstream_upgrade,
        })
    } else {
        Ok(UpgradeHandshake::Forward { response })
    }
}

fn upstream_host_part(upstream: &str) -> &str {
    if let Some(rest) = upstream.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return &rest[..end];
        }
    }
    match upstream.rsplit_once(':') {
        Some((host, _)) => host,
        None => upstream,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tls_config() -> Arc<rustls::ClientConfig> {
        crate::proxy::handler::create_client_tls_config().expect("client TLS config")
    }

    fn upgrade_request() -> Request<Body> {
        Request::builder()
            .method("GET")
            .uri("http://127.0.0.1:1/-/ws")
            .header("host", "example.com")
            .header("x-real-ip", "192.0.2.1")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .header("sec-websocket-version", "13")
            .body(Body::empty())
            .unwrap()
    }

    async fn spawn_head_upstream(
        listener: tokio::net::TcpListener,
        response: &'static [u8],
    ) -> tokio::task::JoinHandle<String> {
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
            stream.write_all(response).await.unwrap();
            stream.flush().await.unwrap();
            String::from_utf8_lossy(&head).to_string()
        })
    }

    #[tokio::test]
    async fn probe_origin_form_target() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());

        let upstream = spawn_head_upstream(
            listener,
            b"HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\n\
              connection: upgrade\r\nsec-websocket-accept: abc\r\n\r\n",
        )
        .await;

        let req = Request::builder()
            .method("GET")
            .uri("/-/ws")
            .header("host", "example.com")
            .header("upgrade", "websocket")
            .header("connection", "upgrade")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .header("sec-websocket-version", "13")
            .body(Body::empty())
            .unwrap();

        let outcome = negotiate_h1_upgrade(
            "http",
            &upstream_addr,
            req,
            tls_config(),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
        .await;

        match outcome {
            Ok(o) => assert_eq!(o.upstream_status(), Some(101)),
            Err(f) => panic!("origin-form probe failed: {f:?}"),
        }
        let sent = upstream.await.unwrap();
        assert!(sent.contains("host: example.com"), "sent: {sent}");
        assert!(sent.starts_with("GET /-/ws HTTP/1.1"), "sent: {sent}");
    }

    #[tokio::test]
    async fn upgrade_request_to_dead_port_fails_with_connect_error() {
        let failure = negotiate_h1_upgrade(
            "http",
            "127.0.0.1:1",
            upgrade_request(),
            tls_config(),
            Duration::from_secs(2),
            Duration::from_secs(5),
        )
        .await;
        match failure {
            Err(f) => assert!(!f.is_timeout(), "unexpected timeout failure: {f:?}"),
            Ok(other) => panic!("expect connect failure, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn connect_timeout_maps_to_connect_timeout_failure() {
        let failure = negotiate_h1_upgrade(
            "http",
            "203.0.113.1:9",
            upgrade_request(),
            tls_config(),
            Duration::from_millis(200),
            Duration::from_secs(5),
        )
        .await;
        match failure {
            Err(UpgradeHandshakeFailure::ConnectTimeout) => {}
            Err(other) => panic!("expect connect timeout, got {:?}", other),
            Ok(other) => panic!("expect failure, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn live_upstream_101_yields_switched_with_relayed_parts() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());

        let upstream = spawn_head_upstream(
            listener,
            b"HTTP/1.1 101 Switching Protocols\r\nserver: gitea\r\n\
              upgrade: websocket\r\nconnection: Upgrade\r\n\
              sec-websocket-accept: HSmrc0sMlYUkAGmm5OPpG2HaGWk=\r\n\r\n",
        )
        .await;

        let mut req = upgrade_request();
        reinject_upgrade_headers(&mut req, "websocket");

        let outcome = negotiate_h1_upgrade(
            "http",
            &upstream_addr,
            req,
            tls_config(),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
        .await
        .expect("negotiation");

        assert_eq!(outcome.upstream_status(), Some(101));

        let sent_head = upstream.await.unwrap();
        assert!(sent_head.contains("upgrade: websocket"));
        assert!(sent_head.contains("host: example.com"));

        match outcome {
            UpgradeHandshake::Switched {
                response_parts,
                upstream_upgrade,
            } => {
                assert_eq!(response_parts.status, StatusCode::SWITCHING_PROTOCOLS);
                assert_eq!(
                    response_parts.headers.get("sec-websocket-accept").unwrap(),
                    "HSmrc0sMlYUkAGmm5OPpG2HaGWk="
                );
                assert_eq!(response_parts.headers.get("server").unwrap(), "gitea");
                drop(upstream_upgrade);
            }
            other => panic!("expected Switched, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn live_upstream_non_101_is_forwarded() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());

        let upstream = spawn_head_upstream(
            listener,
            b"HTTP/1.1 426 Upgrade Required\r\nserver: x\r\ncontent-length: 0\r\n\r\n",
        )
        .await;

        let mut req = upgrade_request();
        reinject_upgrade_headers(&mut req, "websocket");

        let outcome = negotiate_h1_upgrade(
            "http",
            &upstream_addr,
            req,
            tls_config(),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
        .await
        .expect("negotiation");

        let status = outcome.upstream_status();
        upstream.await.unwrap();

        match outcome {
            UpgradeHandshake::Forward { response } => {
                assert_eq!(response.status(), 426);
                assert_eq!(response.headers().get("server").unwrap(), "x");
                assert_eq!(status, Some(426));
            }
            other => panic!("expected Forward, got {other:?}"),
        }
    }

    #[test]
    fn reinject_upgrade_headers_sets_connection_and_upgrade() {
        let mut req = upgrade_request();
        req.headers_mut().remove(axum::http::header::UPGRADE);
        req.headers_mut().remove(CONNECTION);
        reinject_upgrade_headers(&mut req, "websocket");
        assert_eq!(req.headers().get(UPGRADE).unwrap(), "websocket");
        assert_eq!(req.headers().get(CONNECTION).unwrap(), "upgrade");
        assert_eq!(
            req.headers().get("x-real-ip").unwrap(),
            "192.0.2.1"
        );
    }

    #[test]
    fn synthesize_ws_handshake_fields_adds_key_and_version_when_missing() {
        let mut req = Request::builder()
            .method("GET")
            .uri("http://127.0.0.1:1/-/ws")
            .header("host", "example.com")
            .body(Body::empty())
            .unwrap();
        synthesize_ws_handshake_fields_if_missing(&mut req);
        let key = req.headers().get("sec-websocket-key").unwrap().to_str().unwrap();
        assert_eq!(key.len(), 24);
        assert!(key.ends_with("=="));
        assert_eq!(req.headers().get("sec-websocket-version").unwrap(), "13");
    }

    #[test]
    fn synthesize_ws_handshake_fields_generates_distinct_keys() {
        let mut a = upgrade_request();
        a.headers_mut().remove("sec-websocket-key");
        a.headers_mut().remove("sec-websocket-version");
        synthesize_ws_handshake_fields_if_missing(&mut a);
        let mut b = upgrade_request();
        b.headers_mut().remove("sec-websocket-key");
        b.headers_mut().remove("sec-websocket-version");
        synthesize_ws_handshake_fields_if_missing(&mut b);
        assert_ne!(
            a.headers().get("sec-websocket-key"),
            b.headers().get("sec-websocket-key")
        );
    }

    #[test]
    fn synthesize_ws_handshake_fields_preserves_existing_client_headers() {
        let mut req = upgrade_request();
        let key_before = req.headers().get("sec-websocket-key").cloned();
        synthesize_ws_handshake_fields_if_missing(&mut req);
        assert_eq!(req.headers().get("sec-websocket-key"), key_before.as_ref());
        assert_eq!(req.headers().get("sec-websocket-version").unwrap(), "13");
    }

    #[test]
    fn reinject_upgrade_headers_skips_invalid_token_without_panic() {
        let mut req = upgrade_request();
        let headers_before = req.headers().len();
        reinject_upgrade_headers(&mut req, "bad\nvalue");
        assert_eq!(req.headers().get(UPGRADE), None);
        assert_eq!(req.headers().get(CONNECTION).unwrap(), "upgrade");
        assert_eq!(req.headers().len(), headers_before + 1);
    }

    #[test]
    fn apply_101_head_relay_removes_server_and_extensions() {
        let (mut parts, _) = axum::http::Response::builder()
            .status(101)
            .header("server", "gitea")
            .header("sec-websocket-accept", "abc")
            .body(axum::body::Body::empty())
            .unwrap()
            .into_parts();
        parts.extensions.insert(1i32);
        let parts = apply_101_head_relay(parts);
        assert!(parts.headers.get("server").is_none());
        assert_eq!(parts.headers.get("sec-websocket-accept").unwrap(), "abc");
        assert!(parts.extensions.get::<i32>().is_none());
    }

    #[test]
    fn upstream_host_part_splits_ipv4() {
        assert_eq!(upstream_host_part("127.0.0.1:3000"), "127.0.0.1");
    }

    #[test]
    fn upstream_host_part_splits_hostname() {
        assert_eq!(upstream_host_part("gitea:3000"), "gitea");
    }

    #[test]
    fn upstream_host_part_handles_missing_port() {
        assert_eq!(upstream_host_part("gitea"), "gitea");
    }

    #[test]
    fn failure_classification_is_timeout_aware() {
        assert!(UpgradeHandshakeFailure::ConnectTimeout.is_timeout());
        assert!(UpgradeHandshakeFailure::SendTimeout.is_timeout());
        assert!(!UpgradeHandshakeFailure::Connect("econnrefused".to_string()).is_timeout());
        assert_eq!(
            UpgradeHandshakeFailure::ConnectTimeout.error_description(),
            "connect timeout"
        );
    }

    #[test]
    fn upstream_host_part_handles_bracketed_ipv6() {
        assert_eq!(upstream_host_part("[::1]:3000"), "::1");
        assert_eq!(upstream_host_part("[2001:db8::1]:8080"), "2001:db8::1");
    }
}

