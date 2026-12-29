use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

use reverse_proxy::config::dynamic_config::{BodyConfig, DynamicConfig, RateLimitConfig, SiteConfig};

pub const TEST_HOST: &str = "test.local";
const IN_FLIGHT_POLL_INTERVAL: Duration = Duration::from_millis(10);

pub fn make_test_tls_acceptor() -> TlsAcceptor {
    let mut params = rcgen::CertificateParams::new(vec![TEST_HOST.to_string()]).unwrap();
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, TEST_HOST);
    let key_pair = rcgen::KeyPair::generate().unwrap();
    let cert = params.self_signed(&key_pair).unwrap();
    let cert_der = cert.der().clone();
    let key_der = key_pair.serialize_der();
    let private_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));

    let server_config = reverse_proxy::tls::config::build_manual_server_config_from_certs(
        vec![cert_der],
        private_key,
        reverse_proxy::tls::chain::DEFAULT_MAX_SERVED_CHAIN_CERTS,
    )
    .unwrap();
    TlsAcceptor::from(Arc::new(server_config))
}

#[derive(Debug)]
pub struct NoVerifyVerifier;

impl rustls::client::danger::ServerCertVerifier for NoVerifyVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        vec![
            rustls::SignatureScheme::RSA_PKCS1_SHA256,
            rustls::SignatureScheme::ECDSA_NISTP256_SHA256,
            rustls::SignatureScheme::RSA_PSS_SHA256,
            rustls::SignatureScheme::RSA_PKCS1_SHA384,
            rustls::SignatureScheme::ECDSA_NISTP384_SHA384,
            rustls::SignatureScheme::RSA_PSS_SHA384,
            rustls::SignatureScheme::RSA_PKCS1_SHA512,
            rustls::SignatureScheme::RSA_PSS_SHA512,
            rustls::SignatureScheme::ED25519,
        ]
    }
}

pub fn test_client_tls_config(alpn: Option<&[u8]>) -> Arc<rustls::ClientConfig> {
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoVerifyVerifier))
        .with_no_client_auth();
    if let Some(alpn) = alpn {
        config.alpn_protocols = vec![alpn.to_vec()];
    }
    Arc::new(config)
}

pub async fn connect_tls_with_alpn(
    addr: SocketAddr,
    alpn: Option<&[u8]>,
) -> tokio_rustls::client::TlsStream<TcpStream> {
    const CONNECT_DEADLINE: Duration = Duration::from_secs(5);
    let deadline = std::time::Instant::now() + CONNECT_DEADLINE;
    loop {
        match try_connect_tls_with_alpn(addr, alpn).await {
            Ok(stream) => return stream,
            Err(e) if std::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await;
                let _ = e;
            }
            Err(e) => panic!("TLS connect failed after retries: {e}"),
        }
    }
}

async fn try_connect_tls_with_alpn(
    addr: SocketAddr,
    alpn: Option<&[u8]>,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, std::io::Error> {
    let tcp_stream = TcpStream::connect(addr).await?;
    let server_name = rustls::pki_types::ServerName::try_from(TEST_HOST.to_string())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string()))?;
    let connector = tokio_rustls::TlsConnector::from(test_client_tls_config(alpn));
    connector
        .connect(server_name, tcp_stream)
        .await
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::ConnectionAborted, e.to_string()))
}

pub async fn connect_tls(addr: SocketAddr) -> tokio_rustls::client::TlsStream<TcpStream> {
    connect_tls_with_alpn(addr, None).await
}

pub struct HttpsProxy {
    pub addr: SocketAddr,
    pub conn_sem: Arc<reverse_proxy::server::ConnectionSemaphore>,
    pub in_flight: Arc<reverse_proxy::server::InFlightCounter>,
    #[allow(dead_code)]
    shutdown_tx: tokio::sync::watch::Sender<bool>,
}

impl HttpsProxy {
    pub async fn spawn(site: SiteConfig, max_connections: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let config = DynamicConfig::from_sites(
            vec![site],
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
            client_tls_config: reverse_proxy::proxy::create_client_tls_config()
                .expect("client TLS config"),
            ws_refusal_coalescer: reverse_proxy::proxy::RefusalWarnCoalescer::default(),
        });
        let rate_limiter = Arc::new(reverse_proxy::rate_limit::RateLimiter::new(config_arc.clone()));
        let router =
            reverse_proxy::proxy::build_router(proxy_state, config_arc, rate_limiter);
        let conn_sem = reverse_proxy::server::ConnectionSemaphore::new(max_connections);
        let in_flight = reverse_proxy::server::InFlightCounter::new();
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        tokio::spawn({
            let in_flight = in_flight.clone();
            let conn_sem = conn_sem.clone();
            async move {
                reverse_proxy::server::serve_https_listener(
                    listener,
                    make_test_tls_acceptor(),
                    router,
                    shutdown_rx,
                    in_flight,
                    Duration::from_secs(60),
                    Duration::from_secs(10),
                    conn_sem,
                )
                .await;
            }
        });
        Self {
            addr,
            conn_sem,
            in_flight,
            shutdown_tx,
        }
    }

    pub async fn await_idle(&self, timeout: Duration) {
        tokio::time::timeout(timeout, async {
            while self.in_flight.count() > 0 {
                tokio::time::sleep(IN_FLIGHT_POLL_INTERVAL).await;
            }
        })
        .await
        .expect("in-flight connections should drain after teardown");

        let permit = tokio::time::timeout(timeout, self.conn_sem.acquire_owned())
            .await
            .expect("semaphore permit should become acquirable after teardown")
            .expect("semaphore acquire should succeed");
        drop(permit);
    }
}

pub fn ws_site_config(upstream: &str, enable_websockets: bool) -> SiteConfig {
    SiteConfig {
        host: TEST_HOST.to_string(),
        upstream: upstream.to_string(),
        enable_websockets,
        ..Default::default()
    }
}

pub const WS_HANDSHAKE_REQUEST: &[u8] = b"GET /-/ws HTTP/1.1\r\nhost: test.local\r\n\
     upgrade: websocket\r\nconnection: Upgrade\r\n\
     sec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
     sec-websocket-version: 13\r\n\r\n";

pub async fn read_http_response(
    stream: &mut tokio_rustls::client::TlsStream<TcpStream>,
) -> String {
    const RESPONSE_READ_TIMEOUT: Duration = Duration::from_secs(10);
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = tokio::time::timeout(RESPONSE_READ_TIMEOUT, stream.read(&mut chunk))
            .await
            .expect("timeout reading response head")
            .unwrap_or(0);
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || n == 0 {
            break;
        }
    }
    let head_end = match buf.windows(4).position(|w| w == b"\r\n\r\n") {
        Some(pos) => pos + 4,
        None => return String::from_utf8_lossy(&buf).to_string(),
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
    let body_seen = buf.len() - head_end;
    let content_length: Option<usize> = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse().ok());
    match content_length {
        Some(len) if body_seen >= len => {}
        Some(len) => {
            let mut remaining = len - body_seen;
            while remaining > 0 {
                let n = tokio::time::timeout(RESPONSE_READ_TIMEOUT, stream.read(&mut chunk))
                    .await
                    .expect("timeout reading response body")
                    .unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                remaining -= n.min(remaining);
            }
        }
        None => {
            while let Ok(read) =
                tokio::time::timeout(RESPONSE_READ_TIMEOUT, stream.read(&mut chunk)).await
            {
                let n = read.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
        }
    }
    String::from_utf8_lossy(&buf).to_string()
}

