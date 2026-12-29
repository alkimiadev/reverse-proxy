use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::Request;
use axum::response::Response;
use axum::Router;
use http_body::Frame;
use hyper::body::Incoming;
use hyper_util::rt::TokioExecutor;
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_rustls::TlsAcceptor;
use tower::Service;
use tracing::{debug, error, info, warn};

const HTTP2_KEEP_ALIVE_INTERVAL_SECS: u64 = 15;

const ACCEPT_BACKOFF_RESOURCE: Duration = Duration::from_secs(1);
const ACCEPT_BACKOFF_OTHER: Duration = Duration::from_millis(100);
const ACCEPT_ERROR_SUPPRESS: Duration = Duration::from_secs(10);

fn is_transient_accept_error(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
}

fn is_resource_accept_error(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::ConnectionAborted)
        || e.raw_os_error() == Some(libc::EMFILE)
        || e.raw_os_error() == Some(libc::ENFILE)
        || e.raw_os_error() == Some(libc::ENOBUFS)
        || e.raw_os_error() == Some(libc::ENOMEM)
}

struct AcceptErrorReport {
    last_log: Option<Instant>,
    suppressed: usize,
}

impl AcceptErrorReport {
    fn new() -> Self {
        Self {
            last_log: None,
            suppressed: 0,
        }
    }

    fn log(&mut self, error: &std::io::Error) {
        self.suppressed += 1;
        let should_emit = match self.last_log {
            None => true,
            Some(t) => t.elapsed() >= ACCEPT_ERROR_SUPPRESS,
        };
        if should_emit {
            let suppressed = self.suppressed - 1;
            if self.last_log.is_some() {
                error!(
                    error = %error,
                    suppressed = suppressed,
                    backoff_ms = ACCEPT_BACKOFF_RESOURCE.as_millis() as u64,
                    "failed to accept TCP connection; backing off"
                );
            } else {
                error!(error = %error, "failed to accept TCP connection; backing off");
            }
            self.last_log = Some(Instant::now());
            self.suppressed = 0;
        }
    }
}

#[derive(Default)]
struct AcceptErrorReporter {
    reports: Mutex<HashMap<String, AcceptErrorReport>>,
}

impl AcceptErrorReporter {
    fn new() -> Self {
        Self::default()
    }

    fn report(&self, error: &std::io::Error) {
        let key = error.to_string();
        if let Ok(mut reports) = self.reports.lock() {
            reports.entry(key).or_insert_with(AcceptErrorReport::new).log(error);
        }
    }
}

async fn handle_accept_error(reporter: &AcceptErrorReporter, e: std::io::Error) {
    if is_transient_accept_error(&e) {
        return;
    }
    reporter.report(&e);
    if is_resource_accept_error(&e) {
        tokio::time::sleep(ACCEPT_BACKOFF_RESOURCE).await;
    } else {
        tokio::time::sleep(ACCEPT_BACKOFF_OTHER).await;
    }
}

pub const DEFAULT_TLS_HANDSHAKE_TIMEOUT_SECS: u64 = 10;

async fn accept_tls_with_timeout(
    tls_acceptor: TlsAcceptor,
    tcp_stream: tokio::net::TcpStream,
    timeout: Duration,
) -> Result<tokio_rustls::server::TlsStream<tokio::net::TcpStream>, AcceptTlsError> {
    match tokio::time::timeout(timeout, tls_acceptor.accept(tcp_stream)).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(e)) => Err(AcceptTlsError::Handshake(e)),
        Err(_) => Err(AcceptTlsError::Timeout),
    }
}

#[derive(Debug)]
pub enum AcceptTlsError {
    Handshake(std::io::Error),
    Timeout,
}

pub struct InFlightCounter {
    count: AtomicUsize,
    upgraded: AtomicUsize,
}

struct InFlightGuard(Arc<InFlightCounter>);

impl InFlightGuard {
    fn new(counter: Arc<InFlightCounter>) -> Self {
        counter.increment();
        Self(counter)
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.decrement();
    }
}

impl InFlightCounter {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            count: AtomicUsize::new(0),
            upgraded: AtomicUsize::new(0),
        })
    }

    pub fn increment(&self) {
        self.count.fetch_add(1, Ordering::SeqCst);
    }

    pub fn decrement(&self) {
        self.count.fetch_sub(1, Ordering::SeqCst);
    }

    pub fn is_zero(&self) -> bool {
        self.count.load(Ordering::SeqCst) == 0
    }

    pub fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    pub fn increment_upgraded(&self) {
        self.upgraded.fetch_add(1, Ordering::SeqCst);
    }

    pub fn decrement_upgraded(&self) {
        self.upgraded.fetch_sub(1, Ordering::SeqCst);
    }

    pub fn upgraded_count(&self) -> usize {
        self.upgraded.load(Ordering::SeqCst)
    }

    pub fn upgraded_is_zero(&self) -> bool {
        self.upgraded_count() == 0
    }
}

/// Connection semaphore shared across all HTTPS listeners so that
/// `max_connections` acts as a global cap rather than a per-listener cap
/// (review #010 C4).
pub struct ConnectionSemaphore {
    semaphore: Arc<Semaphore>,
    max_connections: usize,
}

impl ConnectionSemaphore {
    pub fn new(max_connections: usize) -> Arc<Self> {
        Arc::new(Self {
            semaphore: Arc::new(Semaphore::new(max_connections)),
            max_connections,
        })
    }

    pub fn max_connections(&self) -> usize {
        self.max_connections
    }

    pub async fn acquire_owned(
        &self,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, tokio::sync::AcquireError> {
        self.semaphore.clone().acquire_owned().await
    }
}

/// Tracks per-connection upgraded (spliced) streams so the connection task
/// keeps holding its semaphore permit / in-flight guard for the entire splice
/// lifetime. The h1 upgrade path registers a guard before returning the 101
/// response and the connection task waits until the tracker is idle before
/// dropping the permit (review #011 C1).
pub struct SpliceTracker {
    idle_state: Arc<IdleState>,
    upgraded: Option<Arc<InFlightCounter>>,
    count: tokio::sync::watch::Sender<usize>,
}

pub type SpliceTrackerHandle = Arc<SpliceTracker>;

impl SpliceTracker {
    pub(crate) fn new(idle_state: Arc<IdleState>, upgraded: Option<Arc<InFlightCounter>>) -> Self {
        Self {
            idle_state,
            upgraded,
            count: tokio::sync::watch::Sender::new(0),
        }
    }

    pub fn register(self: &Arc<Self>) -> SpliceGuard {
        self.count.send_modify(|count| *count += 1);
        self.idle_state.in_flight.fetch_add(1, Ordering::SeqCst);
        if let Some(upgraded) = &self.upgraded {
            upgraded.increment_upgraded();
        }
        SpliceGuard {
            tracker: self.clone(),
        }
    }

    pub(crate) async fn wait_until_idle(&self) {
        let _ = self
            .count
            .subscribe()
            .wait_for(|count| *count == 0)
            .await;
    }

    pub fn active_count(&self) -> usize {
        *self.count.borrow()
    }
}

pub struct SpliceGuard {
    tracker: Arc<SpliceTracker>,
}

impl Drop for SpliceGuard {
    fn drop(&mut self) {
        self.tracker.count.send_modify(|count| *count -= 1);
        self.tracker.idle_state.in_flight.fetch_sub(1, Ordering::SeqCst);
        if let Some(upgraded) = &self.tracker.upgraded {
            upgraded.decrement_upgraded();
        }
        self.tracker.idle_state.touch();
    }
}

#[derive(Debug)]
pub(crate) struct IdleState {
    last_activity: Mutex<Instant>,
    in_flight: AtomicUsize,
}

impl IdleState {
    fn new() -> Self {
        Self {
            last_activity: Mutex::new(Instant::now()),
            in_flight: AtomicUsize::new(0),
        }
    }

    fn touch(&self) {
        *self.last_activity.lock().unwrap() = Instant::now();
    }

    fn idle_for(&self) -> Duration {
        Instant::now().duration_since(*self.last_activity.lock().unwrap())
    }

    fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::SeqCst)
    }
}

#[derive(Clone)]
struct IdleTrackingService<S> {
    inner: S,
    idle_state: Arc<IdleState>,
}

struct IdleTrackingBody<B> {
    inner: Option<B>,
    idle_state: Arc<IdleState>,
    decremented: AtomicBool,
}

impl<B> IdleTrackingBody<B> {
    fn new(inner: B, idle_state: Arc<IdleState>) -> Self {
        Self {
            inner: Some(inner),
            idle_state,
            decremented: AtomicBool::new(false),
        }
    }

    fn release(&self) {
        if !self.decremented.swap(true, Ordering::SeqCst) {
            self.idle_state.in_flight.fetch_sub(1, Ordering::SeqCst);
            self.idle_state.touch();
        }
    }
}

impl<B> Drop for IdleTrackingBody<B> {
    fn drop(&mut self) {
        self.release();
    }
}

impl<B> http_body::Body for IdleTrackingBody<B>
where
    B: http_body::Body + Unpin + Send + 'static,
{
    type Data = B::Data;
    type Error = B::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        let inner = match this.inner.as_mut() {
            Some(b) => b,
            None => return Poll::Ready(None),
        };

        match Pin::new(inner).poll_frame(cx) {
            Poll::Ready(None) => {
                this.release();
                Poll::Ready(None)
            }
            Poll::Ready(Some(Err(e))) => {
                this.release();
                Poll::Ready(Some(Err(e)))
            }
            Poll::Ready(Some(Ok(frame))) => {
                this.idle_state.touch();
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner
            .as_ref()
            .map(|b| b.is_end_stream())
            .unwrap_or(true)
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner
            .as_ref()
            .map(|b| b.size_hint())
            .unwrap_or_default()
    }
}

impl<S> Service<Request<Incoming>> for IdleTrackingService<S>
where
    S: Service<Request<Incoming>, Response = Response> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = std::pin::Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<Incoming>) -> Self::Future {
        self.idle_state.touch();
        self.idle_state.in_flight.fetch_add(1, Ordering::SeqCst);

        let inner_fut = self.inner.call(req);
        let idle_state = self.idle_state.clone();

        Box::pin(async move {
            let result = inner_fut.await;
            match result {
                Ok(resp) => {
                    let (parts, body) = resp.into_parts();
                    let tracked = IdleTrackingBody::new(body, idle_state.clone());
                    let new_body = Body::new(tracked);
                    Ok(Response::from_parts(parts, new_body))
                }
                Err(e) => {
                    idle_state.in_flight.fetch_sub(1, Ordering::SeqCst);
                    idle_state.touch();
                    Err(e)
                }
            }
        })
    }
}

async fn idle_watchdog(idle_state: Arc<IdleState>, timeout: Duration) {
    loop {
        let idle_for = idle_state.idle_for();
        let remaining = timeout.saturating_sub(idle_for);

        let sleep_dur = if idle_state.in_flight() > 0 {
            timeout
        } else if !remaining.is_zero() {
            remaining
        } else {
            return;
        };

        tokio::time::sleep(sleep_dur).await;

        if idle_state.in_flight() == 0 && idle_state.idle_for() >= timeout {
            return;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn serve_https_listener(
    tcp_listener: TcpListener,
    tls_acceptor: TlsAcceptor,
    router: Router,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
    in_flight: Arc<InFlightCounter>,
    connection_idle_timeout: Duration,
    tls_handshake_timeout: Duration,
    conn_sem: Arc<ConnectionSemaphore>,
) {
    let local_addr = tcp_listener.local_addr();
    let accept_errors = Arc::new(AcceptErrorReporter::new());

    loop {
        tokio::select! {
            accept_result = tcp_listener.accept() => {
                let (tcp_stream, remote_addr) = match accept_result {
                    Ok(conn) => conn,
                    Err(e) => {
                        handle_accept_error(&accept_errors, e).await;
                        continue;
                    }
                };

                let tls_acceptor = tls_acceptor.clone();
                let router = router.clone();
                let in_flight = in_flight.clone();

                let permit = match conn_sem.acquire_owned().await {
                    Ok(permit) => permit,
                    Err(e) => {
                        error!(error = %e, "connection semaphore closed");
                        tokio::time::sleep(ACCEPT_BACKOFF_OTHER).await;
                        continue;
                    }
                };

                tokio::spawn(async move {
                    let in_flight_guard = InFlightGuard::new(in_flight.clone());
                    let _permit = permit;

                    let tls_result = match accept_tls_with_timeout(
                        tls_acceptor,
                        tcp_stream,
                        tls_handshake_timeout,
                    )
                    .await
                    {
                        Ok(stream) => stream,
                        Err(AcceptTlsError::Timeout) => {
                            warn!(
                                remote_addr = %remote_addr,
                                timeout_secs = tls_handshake_timeout.as_secs(),
                                "TLS handshake timeout; closing stalled handshake"
                            );
                            return;
                        }
                        Err(AcceptTlsError::Handshake(e)) => {
                            warn!(error = %e, remote_addr = %remote_addr, "TLS handshake failed");
                            return;
                        }
                    };

                    let tls_stream = tls_result;

                    let alpn = tls_stream.get_ref().1.alpn_protocol();
                    let is_h2 = alpn == Some(b"h2");

                    let idle_state = Arc::new(IdleState::new());
                    let splices = SpliceTrackerHandle::new(SpliceTracker::new(
                        idle_state.clone(),
                        Some(in_flight.clone()),
                    ));

                    let svc = ConnectInfoService {
                        inner: router.into_service::<Incoming>(),
                        remote_addr,
                        splices: splices.clone(),
                    };
                    let svc = IdleTrackingService {
                        inner: svc,
                        idle_state: idle_state.clone(),
                    };
                    let svc = TowerToHyperService::new(svc);

                    let io = hyper_util::rt::TokioIo::new(tls_stream);

                    if is_h2 {
                        let mut builder = hyper::server::conn::http2::Builder::new(TokioExecutor::new());
                        builder
                            .timer(hyper_util::rt::TokioTimer::new())
                            .keep_alive_interval(Some(Duration::from_secs(HTTP2_KEEP_ALIVE_INTERVAL_SECS)))
                            .keep_alive_timeout(connection_idle_timeout)
                            .enable_connect_protocol();

                        tokio::select! {
                            result = builder.serve_connection(io, svc) => {
                                if let Err(e) = result {
                                    error!(error = %e, "HTTPS/2 connection error");
                                }
                            }
                            _ = idle_watchdog(idle_state.clone(), connection_idle_timeout) => {
                                debug!(
                                    remote_addr = %remote_addr,
                                    idle_timeout_secs = connection_idle_timeout.as_secs(),
                                    "closing idle HTTP/2 connection (no real request activity)"
                                );
                            }
                        }
                    } else {
                        let mut builder = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
                        builder
                            .http1()
                            .timer(hyper_util::rt::TokioTimer::new())
                            .header_read_timeout(Some(connection_idle_timeout));
                        builder
                            .http2()
                            .timer(hyper_util::rt::TokioTimer::new())
                            .keep_alive_interval(Some(Duration::from_secs(HTTP2_KEEP_ALIVE_INTERVAL_SECS)))
                            .keep_alive_timeout(connection_idle_timeout)
                            .enable_connect_protocol();

                        tokio::select! {
                            result = builder.serve_connection_with_upgrades(io, svc) => {
                                if let Err(e) = result {
                                    if let Some(hyper_err) = e.downcast_ref::<hyper::Error>() {
                                    if hyper_err.is_incomplete_message() {
                                        return;
                                    }
                                    }
                                    error!(error = %e, "HTTPS connection error");
                                }
                            }
                            _ = idle_watchdog(idle_state.clone(), connection_idle_timeout) => {
                                debug!(
                                    remote_addr = %remote_addr,
                                    idle_timeout_secs = connection_idle_timeout.as_secs(),
                                    "closing idle connection (no real request activity)"
                                );
                            }
                        }
                    }

                    drop(in_flight_guard);

                    splices.wait_until_idle().await;
                });
            }
            _ = shutdown_rx.changed() => {
                if let Ok(addr) = local_addr {
                    info!(addr = %addr, "HTTPS listener shutting down");
                }
                break;
            }
        }
    }
}

/// Wait for in-flight connections to drain, with a timeout.
/// Returns the number of connections still in-flight when the timeout expired (0 if all drained).
pub async fn drain_in_flight(
    in_flight: &Arc<InFlightCounter>,
    timeout: std::time::Duration,
) -> usize {
    let start = std::time::Instant::now();
    loop {
        if in_flight.is_zero() {
            return 0;
        }
        if start.elapsed() >= timeout {
            return in_flight.count.load(Ordering::SeqCst);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

pub const UPGRADED_DRAIN_GRACE_SECS: u64 = 5;

/// Drain policy for upgraded (spliced) connections: a short, fixed grace
/// period independent of `shutdown_timeout_secs`. Ordinary HTTP connections
/// drain via `drain_in_flight` first; spliced streams are never waited on
/// through the generic path, so their lifetime cannot exhaust the HTTP grace.
/// When this function returns, surviving splices are force-closed by process
/// exit (the runtime is torn down right after in `main`).
pub async fn drain_upgraded_connections(
    in_flight: &Arc<InFlightCounter>,
    grace: Duration,
) -> usize {
    let start = std::time::Instant::now();
    loop {
        if in_flight.upgraded_is_zero() {
            return 0;
        }
        if start.elapsed() >= grace {
            return in_flight.upgraded_count();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[derive(Clone)]
struct ConnectInfoService<S> {
    inner: S,
    remote_addr: SocketAddr,
    splices: SpliceTrackerHandle,
}

impl<S> Service<Request<Incoming>> for ConnectInfoService<S>
where
    S: Service<Request<Incoming>, Response = Response> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request<Incoming>) -> Self::Future {
        req.extensions_mut().insert(ConnectInfo(self.remote_addr));
        req.extensions_mut().insert(self.splices.clone());
        self.inner.call(req)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Error;
    use std::time::Duration;

    fn emfile() -> Error {
        Error::from_raw_os_error(libc::EMFILE)
    }

    #[test]
    fn transient_accept_errors_are_wouldblock_or_interrupted() {
        assert!(is_transient_accept_error(&Error::new(
            ErrorKind::WouldBlock,
            "would block"
        )));
        assert!(is_transient_accept_error(&Error::new(
            ErrorKind::Interrupted,
            "interrupted"
        )));
        assert!(!is_transient_accept_error(&emfile()));
    }

    #[test]
    fn resource_accept_errors_include_emfile_enfile_enobufs_enomem() {
        for errno in [libc::EMFILE, libc::ENFILE, libc::ENOBUFS, libc::ENOMEM] {
            assert!(is_resource_accept_error(&Error::from_raw_os_error(errno)));
        }
        assert!(is_resource_accept_error(&Error::new(
            ErrorKind::ConnectionAborted,
            "aborted"
        )));
        assert!(!is_resource_accept_error(&Error::new(
            ErrorKind::PermissionDenied,
            "denied"
        )));
        assert!(!is_resource_accept_error(&Error::other("other")));
    }

    #[test]
    fn resource_error_kinds_are_not_transient() {
        for errno in [libc::EMFILE, libc::ENFILE, libc::ENOBUFS, libc::ENOMEM] {
            assert!(!is_transient_accept_error(&Error::from_raw_os_error(errno)));
        }
    }

    #[test]
    fn reporter_emits_first_error_immediately() {
        let mut report = AcceptErrorReport::new();
        assert!(report.last_log.is_none());
        report.log(&emfile());
        assert!(report.last_log.is_some());
        assert_eq!(report.suppressed, 0);
    }

    #[test]
    fn reporter_suppresses_repeats_within_window() {
        let mut report = AcceptErrorReport::new();
        report.log(&emfile());
        for _ in 0..1000 {
            report.log(&emfile());
        }
        assert_eq!(report.suppressed, 1000);
    }

    #[test]
    fn reporter_emits_summary_after_window_with_suppressed_count() {
        let mut report = AcceptErrorReport::new();
        report.log(&emfile());
        report.last_log = Some(Instant::now() - ACCEPT_ERROR_SUPPRESS);
        report.suppressed = 5_558_248;
        report.log(&emfile());
        assert_eq!(report.suppressed, 0);
        assert!(report.last_log.unwrap() > Instant::now() - Duration::from_secs(1));
    }

    #[test]
    fn reporter_keys_by_error_signature() {
        let reporter = AcceptErrorReporter::new();
        reporter.report(&emfile());
        reporter.report(&Error::from_raw_os_error(libc::ENFILE));
        let reports = reporter.reports.lock().unwrap();
        assert_eq!(reports.len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn accept_tls_with_timeout_times_out_on_stalled_handshake() {
        use tokio::io::AsyncReadExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let client = tokio::spawn(async move {
            let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
            let mut stream = stream;
            let mut buf = [0u8; 16];
            let _ = stream.read(&mut buf).await;
        });

        let (tcp_stream, _remote_addr) = listener.accept().await.unwrap();
        let tls_acceptor = test_tls_acceptor();

        let start = tokio::time::Instant::now();
        let result =
            accept_tls_with_timeout(tls_acceptor, tcp_stream, Duration::from_secs(3)).await;
        client.abort();

        assert!(matches!(result, Err(AcceptTlsError::Timeout)));
        assert_eq!(start.elapsed(), Duration::from_secs(3));
    }

    #[tokio::test]
    async fn accept_tls_with_timeout_completes_real_handshake() {
        use tokio::net::TcpListener;
        use tokio_rustls::TlsConnector;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let client_config = test_client_tls_config();
        let connector = TlsConnector::from(client_config);
        let server_name =
            rustls::pki_types::ServerName::try_from("test.local".to_string()).unwrap();

        let client = tokio::spawn(async move {
            let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
            connector.connect(server_name, stream).await
        });

        let (tcp_stream, _remote_addr) = listener.accept().await.unwrap();
        let tls_acceptor = test_tls_acceptor();

        let result = accept_tls_with_timeout(
            tls_acceptor,
            tcp_stream,
            Duration::from_secs(5),
        )
        .await;

        assert!(result.is_ok(), "real handshake should complete: {result:?}");
        client.abort();
    }

    fn test_tls_acceptor() -> TlsAcceptor {
        use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

        let mut params = rcgen::CertificateParams::new(vec!["test.local".to_string()]).unwrap();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "test.local");
        let key_pair = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&key_pair).unwrap();
        let cert_der = cert.der().clone();
        let key_der = key_pair.serialize_der();
        let private_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));

        let config = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], private_key)
            .unwrap();
        TlsAcceptor::from(std::sync::Arc::new(config))
    }

    fn test_client_tls_config() -> std::sync::Arc<rustls::ClientConfig> {
        let config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(std::sync::Arc::new(UnverifiedCert))
            .with_no_client_auth();
        std::sync::Arc::new(config)
    }

    #[derive(Debug)]
    struct UnverifiedCert;

    impl rustls::client::danger::ServerCertVerifier for UnverifiedCert {
        fn verify_server_cert(
            &self,
            _end_entity: &rustls::pki_types::CertificateDer<'_>,
            _intermediates: &[rustls::pki_types::CertificateDer<'_>],
            _server_name: &rustls::pki_types::ServerName<'_>,
            _ocsp_response: &[u8],
            _now: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &rustls::pki_types::CertificateDer<'_>,
            _dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }

        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &rustls::pki_types::CertificateDer<'_>,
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

    #[tokio::test(start_paused = true)]
    async fn handle_accept_error_sleeps_on_resource_errors() {
        let reporter = AcceptErrorReporter::new();
        let start = tokio::time::Instant::now();
        handle_accept_error(&reporter, emfile()).await;
        assert_eq!(start.elapsed(), ACCEPT_BACKOFF_RESOURCE);
    }

    #[tokio::test(start_paused = true)]
    async fn handle_accept_error_sleeps_less_on_other_errors() {
        let reporter = AcceptErrorReporter::new();
        let start = tokio::time::Instant::now();
        handle_accept_error(&reporter, Error::other("boom")).await;
        assert_eq!(start.elapsed(), ACCEPT_BACKOFF_OTHER);
    }

    #[tokio::test(start_paused = true)]
    async fn handle_accept_error_does_not_sleep_on_transient_errors() {
        let reporter = AcceptErrorReporter::new();
        let start = tokio::time::Instant::now();
        handle_accept_error(
            &reporter,
            Error::new(ErrorKind::Interrupted, "interrupted"),
        )
        .await;
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[test]
    fn idle_state_starts_not_idle() {
        let state = IdleState::new();
        assert!(state.idle_for() < Duration::from_millis(100));
        assert_eq!(state.in_flight(), 0);
    }

    #[tokio::test]
    async fn splice_tracker_register_and_drop_updates_counts() {
        let idle_state = Arc::new(IdleState::new());
        let upgraded = InFlightCounter::new();
        let tracker = SpliceTrackerHandle::new(SpliceTracker::new(idle_state.clone(), Some(upgraded.clone())));
        assert_eq!(tracker.active_count(), 0);

        let guard = tracker.register();
        assert_eq!(tracker.active_count(), 1);
        assert_eq!(idle_state.in_flight(), 1);
        assert_eq!(upgraded.upgraded_count(), 1);

        drop(guard);
        assert_eq!(tracker.active_count(), 0);
        assert_eq!(idle_state.in_flight(), 0);
        assert_eq!(upgraded.upgraded_count(), 0);

        tracker.wait_until_idle().await;
    }

    #[tokio::test]
    async fn splice_tracker_wait_returns_immediately_when_idle() {
        let idle_state = Arc::new(IdleState::new());
        let tracker =
            SpliceTrackerHandle::new(SpliceTracker::new(idle_state.clone(), Some(InFlightCounter::new())));
        let start = Instant::now();
        tracker.wait_until_idle().await;
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn splice_tracker_wait_blocks_until_all_guards_dropped() {
        let idle_state = Arc::new(IdleState::new());
        let tracker =
            SpliceTrackerHandle::new(SpliceTracker::new(idle_state.clone(), Some(InFlightCounter::new())));
        let guard = tracker.register();

        let waiter = tokio::spawn({
            let tracker = tracker.clone();
            async move {
                tracker.wait_until_idle().await;
            }
        });

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished(), "waiter should still be waiting");

        drop(guard);
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("waiter unblocked after guard drop")
            .unwrap();
    }

    #[tokio::test]
    async fn splice_tracker_keeps_idle_watchdog_blocked() {
        let idle_state = Arc::new(IdleState::new());
        let tracker =
            SpliceTrackerHandle::new(SpliceTracker::new(idle_state.clone(), Some(InFlightCounter::new())));
        let _guard = tracker.register();

        let result = tokio::time::timeout(
            Duration::from_millis(200),
            idle_watchdog(idle_state.clone(), Duration::from_millis(50)),
        )
        .await;
        assert!(
            result.is_err(),
            "watchdog must not fire while a splice guard keeps in-flight > 0"
        );
    }

    #[tokio::test]
    async fn connection_semaphore_reports_cap() {
        let sem = ConnectionSemaphore::new(7);
        assert_eq!(sem.max_connections(), 7);
    }

    #[tokio::test]
    async fn connection_semaphore_permits_are_shared_across_clones() {
        let sem = ConnectionSemaphore::new(2);

        let p1 = sem.acquire_owned().await.unwrap();
        let p2 = sem.acquire_owned().await.unwrap();

        let clone = Arc::clone(&sem);
        let blocked = tokio::time::timeout(Duration::from_millis(100), clone.acquire_owned()).await;
        assert!(
            blocked.is_err(),
            "third acquire through a clone must block once the shared pool of 2 is exhausted"
        );

        drop(p1);
        drop(p2);

        let p3 = sem.acquire_owned().await.expect("permits released, acquire succeeds");
        drop(p3);
    }

    #[test]
    fn idle_state_touch_updates_last_activity() {
        let state = IdleState::new();
        std::thread::sleep(Duration::from_millis(50));
        assert!(state.idle_for() >= Duration::from_millis(50));

        state.touch();
        assert!(state.idle_for() < Duration::from_millis(10));
    }

    #[test]
    fn idle_state_in_flight_tracks_increments_and_decrements() {
        let state = IdleState::new();
        assert_eq!(state.in_flight(), 0);
        state.in_flight.fetch_add(1, Ordering::SeqCst);
        assert_eq!(state.in_flight(), 1);
        state.in_flight.fetch_add(1, Ordering::SeqCst);
        assert_eq!(state.in_flight(), 2);
        state.in_flight.fetch_sub(1, Ordering::SeqCst);
        assert_eq!(state.in_flight(), 1);
    }

    #[tokio::test]
    async fn idle_watchdog_fires_after_timeout_when_idle() {
        let state = Arc::new(IdleState::new());
        let timeout = Duration::from_millis(50);

        let start = Instant::now();
        idle_watchdog(state.clone(), timeout).await;
        let elapsed = start.elapsed();

        assert!(
            elapsed >= timeout,
            "watchdog fired before timeout: {:?} < {:?}",
            elapsed,
            timeout
        );
        assert!(
            elapsed < timeout + Duration::from_millis(100),
            "watchdog took too long: {:?}",
            elapsed
        );
    }

    #[tokio::test]
    async fn idle_watchdog_does_not_fire_while_request_in_flight() {
        let state = Arc::new(IdleState::new());
        let timeout = Duration::from_millis(50);

        state.in_flight.fetch_add(1, Ordering::SeqCst);

        let watchdog = tokio::time::timeout(
            Duration::from_millis(200),
            idle_watchdog(state.clone(), timeout),
        );

        let result = watchdog.await;
        assert!(
            result.is_err(),
            "watchdog fired while a request was in-flight (should have kept sleeping)"
        );
        assert_eq!(state.in_flight(), 1);
    }

    #[tokio::test]
    async fn idle_watchdog_resets_after_request_completes() {
        let state = Arc::new(IdleState::new());
        let timeout = Duration::from_millis(50);

        state.in_flight.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(30));

        state.in_flight.fetch_sub(1, Ordering::SeqCst);
        state.touch();

        let start = Instant::now();
        idle_watchdog(state.clone(), timeout).await;
        let elapsed = start.elapsed();

        assert!(
            elapsed >= timeout,
            "watchdog fired before full timeout after touch(): {:?} < {:?}",
            elapsed,
            timeout
        );
    }

    #[tokio::test]
    async fn idle_watchdog_rechecks_after_short_sleep_when_partially_idle() {
        let total_started = Instant::now();
        let state = Arc::new(IdleState::new());
        let timeout = Duration::from_millis(100);

        std::thread::sleep(Duration::from_millis(40));

        let start = Instant::now();
        idle_watchdog(state.clone(), timeout).await;
        let elapsed = start.elapsed();

        assert!(
            total_started.elapsed() >= timeout,
            "watchdog fired before full timeout across partial idle: {:?} total after {:?} sleep",
            elapsed,
            Duration::from_millis(40)
        );
        assert!(
            elapsed < Duration::from_millis(200),
            "watchdog took too long: {:?}",
            elapsed
        );
    }

    #[tokio::test]
    async fn idle_watchdog_never_fires_with_persistent_in_flight() {
        let state = Arc::new(IdleState::new());
        let timeout = Duration::from_millis(50);

        state.in_flight.fetch_add(1, Ordering::SeqCst);

        let result = tokio::time::timeout(
            Duration::from_millis(300),
            idle_watchdog(state.clone(), timeout),
        )
        .await;

        assert!(result.is_err(), "watchdog should not fire with in-flight > 0");
    }

    fn ws_e2e_proxy_router(upstream: String) -> Router {
        use crate::config::dynamic_config::{
            BodyConfig, DynamicConfig, RateLimitConfig, SiteConfig,
        };
        use crate::proxy::ProxyState;

        let site = SiteConfig {
            host: "example.com".to_string(),
            enable_websockets: true,
            upstream,
            ..Default::default()
        };
        let state = Arc::new(ProxyState {
            config: Arc::new(arc_swap::ArcSwap::from_pointee(
                DynamicConfig::from_sites(
                    vec![site],
                    RateLimitConfig {
                        requests_per_second: 100,
                        burst: 100,
                    },
                    BodyConfig { limit_bytes: 104857600 },
                ),
            )),
            http_client: crate::proxy::create_http_client(),
            https_client: crate::proxy::create_https_client(
                crate::proxy::create_client_tls_config().expect("client TLS config"),
            )
            .expect("HTTPS client"),
            client_tls_config: crate::proxy::create_client_tls_config().expect("client TLS config"),
            ws_refusal_coalescer: crate::proxy::upgrade::RefusalWarnCoalescer::default(),
        });
        crate::proxy::proxy_router(state)
    }

    async fn spawn_ws_echo_upstream() -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream = listener.local_addr().unwrap().to_string();
        let task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 8192];
            let mut head = Vec::new();
            loop {
                let read = sock.read(&mut buf).await.unwrap();
                head.extend_from_slice(&buf[..read]);
                if head.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
            assert!(
                head.contains("upgrade: websocket"),
                "upstream must receive re-injected upgrade header, got:\n{head}"
            );
            assert!(
                head.contains("connection: upgrade"),
                "upstream must receive connection: upgrade, got:\n{head}"
            );
            assert!(
                head.contains("host: example.com"),
                "upstream must receive rewritten host, got:\n{head}"
            );
            assert!(
                head.contains("x-real-ip: 127.0.0.1"),
                "upstream must receive injected proxy headers, got:\n{head}"
            );
            sock.write_all(
                b"HTTP/1.1 101 Switching Protocols\r\nserver: gitea\r\n\
                  upgrade: websocket\r\nconnection: Upgrade\r\n\
                  sec-websocket-accept: HSmrc0sMlYUkAGmm5OPpG2HaGWk=\r\n\r\n",
            )
            .await
            .unwrap();
            loop {
                let read = match sock.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(read) => read,
                    Err(_) => break,
                };
                if sock.write_all(&buf[..read]).await.is_err() {
                    break;
                }
            }
        });
        (upstream, task)
    }

    async fn ws_e2e_serve(
        router: Router,
        conn_sem: Arc<ConnectionSemaphore>,
        idle_timeout: Duration,
    ) -> (
        std::net::SocketAddr,
        Arc<InFlightCounter>,
        tokio::sync::watch::Sender<bool>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let in_flight = InFlightCounter::new();
        let handle = tokio::spawn(serve_https_listener(
            listener,
            test_h2_tls_acceptor(),
            router,
            shutdown_rx,
            in_flight.clone(),
            idle_timeout,
            Duration::from_secs(10),
            conn_sem,
        ));
        (addr, in_flight, shutdown_tx, handle)
    }

    #[tokio::test]
    async fn h1_spliced_stream_survives_idle_and_header_timeouts_while_exchanging_frames() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_rustls::TlsConnector;

        let idle_timeout = Duration::from_millis(200);
        let (upstream, upstream_echo) = spawn_ws_echo_upstream().await;
        let router = ws_e2e_proxy_router(upstream);

        let conn_sem = ConnectionSemaphore::new(1);
        let (proxy_addr, in_flight, shutdown_tx, listener_task) =
            ws_e2e_serve(router, conn_sem.clone(), idle_timeout).await;

        let connector = TlsConnector::from(test_client_tls_config());
        let server_name =
            rustls::pki_types::ServerName::try_from("test.local".to_string()).unwrap();

        let mut tls_stream = loop {
            let attempt = tokio::net::TcpStream::connect(proxy_addr).await.unwrap();
            match connector.connect(server_name.clone(), attempt).await {
                Ok(stream) => break stream,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        };

        tls_stream
            .write_all(
                b"GET /-/ws HTTP/1.1\r\nhost: example.com\r\n\
                  upgrade: websocket\r\nconnection: Upgrade\r\n\
                  sec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
                  sec-websocket-version: 13\r\n\r\n",
            )
            .await
            .unwrap();

        let mut response_head = Vec::new();
        let mut chunk = [0u8; 512];
        loop {
            let read = tls_stream.read(&mut chunk).await.unwrap();
            response_head.extend_from_slice(&chunk[..read]);
            if response_head.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let head = String::from_utf8_lossy(&response_head).to_ascii_lowercase();
        assert!(
            head.starts_with("http/1.1 101 switching protocols"),
            "expected 101, got:\n{head}"
        );

        async fn read_exact_frame(stream: &mut tokio_rustls::client::TlsStream<tokio::net::TcpStream>, wanted: usize, chunk: &mut [u8]) {
            let mut got = 0;
            while got < wanted {
                let n = tokio::time::timeout(Duration::from_secs(2), stream.read(chunk))
                    .await
                    .expect("frame read timed out")
                    .expect("proxy closed the spliced stream mid-frame");
                assert!(n > 0, "spliced stream was closed by the proxy");
                got += n;
            }
        }

        for i in 0..15u32 {
            let payload = format!("frame-{i}");
            tls_stream.write_all(payload.as_bytes()).await.unwrap();
            read_exact_frame(&mut tls_stream, payload.len(), &mut chunk).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let total_idle_cycles = idle_timeout * 4;
        tokio::time::sleep(total_idle_cycles).await;

        tls_stream.write_all(b"after-idle-window").await.unwrap();
        read_exact_frame(&mut tls_stream, b"after-idle-window".len(), &mut chunk).await;

        assert_eq!(
            in_flight.count(),
            0,
            "active spliced stream must not hold the generic in-flight counter"
        );
        assert_eq!(
            in_flight.upgraded_count(),
            1,
            "active spliced stream must be counted under upgraded_connections"
        );

        let still_held = tokio::time::timeout(Duration::from_millis(250), conn_sem.acquire_owned()).await;
        assert!(
            still_held.is_err(),
            "spliced stream must keep its connection semaphore slot while open"
        );

        drop(tls_stream);

        tokio::time::timeout(Duration::from_secs(5), upstream_echo)
            .await
            .expect("upstream echo should end after client teardown")
            .unwrap();

        let released = tokio::time::timeout(Duration::from_secs(5), conn_sem.acquire_owned())
            .await
            .expect("permit must be released after teardown")
            .expect("acquire must succeed");
        drop(released);
        drop(shutdown_tx);
        listener_task.abort();
    }

    fn test_h2_tls_acceptor() -> TlsAcceptor {
        use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

        let mut params = rcgen::CertificateParams::new(vec!["test.local".to_string()]).unwrap();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "test.local");
        let key_pair = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&key_pair).unwrap();
        let cert_der = cert.der().clone();
        let key_der = key_pair.serialize_der();
        let private_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));

        let mut config = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], private_key)
            .unwrap();
        config.alpn_protocols = vec![b"h2".to_vec()];
        TlsAcceptor::from(std::sync::Arc::new(config))
    }

    fn test_h2_client_tls_config() -> std::sync::Arc<rustls::ClientConfig> {
        let mut config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(std::sync::Arc::new(UnverifiedCert))
            .with_no_client_auth();
        config.alpn_protocols = vec![b"h2".to_vec()];
        std::sync::Arc::new(config)
    }

    async fn h2_recv_data(recv: &mut h2::RecvStream) -> Option<Vec<u8>> {
        std::future::poll_fn(|cx| match recv.poll_data(cx) {
            Poll::Ready(Some(Ok(bytes))) => {
                let _ = recv.flow_control().release_capacity(bytes.len());
                Poll::Ready(Some(Ok(bytes.to_vec())))
            }
            Poll::Ready(Some(Err(e))) => Poll::Ready(Some(Err(e))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        })
        .await
        .transpose()
        .expect("h2 data frame error")
    }

    #[tokio::test]
    async fn h2_spliced_stream_survives_idle_and_keepalive_while_exchanging_frames() {
        use tokio_rustls::TlsConnector;

        let idle_timeout = Duration::from_millis(200);
        let (upstream, upstream_echo) = spawn_ws_echo_upstream().await;
        let router = ws_e2e_proxy_router(upstream);

        let conn_sem = ConnectionSemaphore::new(1);
        let (proxy_addr, in_flight, shutdown_tx, listener_task) =
            ws_e2e_serve(router, conn_sem.clone(), idle_timeout).await;

        let connector = TlsConnector::from(test_h2_client_tls_config());
        let server_name =
            rustls::pki_types::ServerName::try_from("test.local".to_string()).unwrap();

        let tls_stream = loop {
            let attempt = tokio::net::TcpStream::connect(proxy_addr).await.unwrap();
            match connector.connect(server_name.clone(), attempt).await {
                Ok(stream) => break stream,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        };

        assert_eq!(
            tls_stream.get_ref().1.alpn_protocol(),
            Some(&b"h2"[..]),
            "test requires a real h2 connection"
        );

        let (mut sender, conn) = h2::client::handshake(tls_stream).await.expect("h2 handshake");
        let conn_task = tokio::spawn(async move {
            let _ = conn.await;
        });

        let mut req = hyper::http::Request::builder()
            .method("CONNECT")
            .uri("https://example.com/-/ws")
            .body(())
            .unwrap();
        req.extensions_mut()
            .insert(h2::ext::Protocol::from_static("websocket"));

        let (resp_fut, mut send_stream) = sender
            .send_request(req, false)
            .expect("send extended");
        let (parts, mut recv_stream) = tokio::time::timeout(Duration::from_secs(5), resp_fut)
            .await
            .expect("extended CONNECT response timed out")
            .expect("h2 stream error")
            .into_parts();
        assert_eq!(
            parts.status,
            hyper::http::StatusCode::OK,
            "RFC 8441 successful CONNECT response must be 2xx"
        );

        send_stream
            .send_data(hyper::body::Bytes::from_static(b"first-frame-0"), false)
            .unwrap();
        let first = tokio::time::timeout(Duration::from_secs(5), h2_recv_data(&mut recv_stream))
            .await
            .expect("first echo timed out")
            .expect("h2 stream ended unexpectedly while waiting for echo");
        assert_eq!(first, b"first-frame-0");

        for i in 0..3u32 {
            let payload = format!("echo-h2-{i}");
            send_stream
                .send_data(hyper::body::Bytes::copy_from_slice(payload.as_bytes()), false)
                .unwrap();
            let frame =
                tokio::time::timeout(Duration::from_secs(2), h2_recv_data(&mut recv_stream))
                    .await
                    .expect("echo loop timed out")
                    .expect("h2 stream ended unexpectedly during echo loop");
            assert_eq!(frame, payload.as_bytes());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        send_stream
            .send_data(hyper::body::Bytes::from_static(b"first-h2-frame-after-idle-window"), false)
            .unwrap();
        let idle_echo =
            tokio::time::timeout(Duration::from_secs(5), h2_recv_data(&mut recv_stream))
                .await
                .expect("post-idle echo timed out")
                .expect("h2 stream ended unexpectedly after idle echo");
        assert_eq!(idle_echo, b"first-h2-frame-after-idle-window");

        let total_idle_cycles = idle_timeout * 4;
        tokio::time::sleep(total_idle_cycles).await;

        send_stream
            .send_data(hyper::body::Bytes::from_static(b"after-h2-idle-window"), false)
            .unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(5), h2_recv_data(&mut recv_stream))
            .await
            .expect("post-idle-window echo timed out")
            .expect("h2 stream ended unexpectedly after idle window");
        assert_eq!(frame, b"after-h2-idle-window");

        assert_eq!(
            in_flight.count(),
            1,
            "the h2 connection carrying the spliced extended-CONNECT stream stays in flight (unlike h1, the dispatch future spans the whole stream lifetime)"
        );
        assert_eq!(
            in_flight.upgraded_count(),
            1,
            "active spliced h2 stream must be counted under upgraded_connections"
        );

        let still_held = tokio::time::timeout(Duration::from_millis(250), conn_sem.acquire_owned()).await;
        assert!(
            still_held.is_err(),
            "spliced h2 stream must keep its connection semaphore slot while open"
        );

        send_stream
            .send_data(hyper::body::Bytes::new(), true)
            .unwrap();

        tokio::time::timeout(Duration::from_secs(5), upstream_echo)
            .await
            .expect("upstream echo should end after h2 client teardown")
            .unwrap();

        let released = tokio::time::timeout(Duration::from_secs(5), conn_sem.acquire_owned())
            .await
            .expect("permit must be released after h2 teardown")
            .expect("acquire must succeed");
        drop(released);

        tokio::time::timeout(Duration::from_secs(5), async {
            while in_flight.upgraded_count() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("upgraded counter must be released after h2 teardown");


        drop(recv_stream);
        drop(shutdown_tx);
        drop(conn_task);
        listener_task.abort();
    }

    #[tokio::test]
    async fn drain_upgraded_returns_immediately_when_no_splices() {
        let counter = InFlightCounter::new();
        let start = Instant::now();
        let remaining = drain_upgraded_connections(&counter, Duration::from_secs(5)).await;
        assert_eq!(remaining, 0);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "idle counter must not consume the grace period"
        );
    }

    #[tokio::test]
    async fn drain_upgraded_unblocks_as_soon_as_splices_release() {
        let counter = InFlightCounter::new();
        let idle_state = Arc::new(IdleState::new());
        let tracker = SpliceTrackerHandle::new(SpliceTracker::new(
            idle_state,
            Some(counter.clone()),
        ));
        let guard = tracker.register();

        let dropper = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(guard);
        });

        let start = Instant::now();
        let remaining = drain_upgraded_connections(&counter, Duration::from_secs(5)).await;
        drop(dropper);
        assert_eq!(remaining, 0);
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "drain should complete on splice release, well before the grace period"
        );
    }

    #[tokio::test]
    async fn drain_upgraded_expires_after_grace_with_live_splice() {
        let counter = InFlightCounter::new();
        let idle_state = Arc::new(IdleState::new());
        let tracker = SpliceTrackerHandle::new(SpliceTracker::new(
            idle_state,
            Some(counter.clone()),
        ));
        let _guard = tracker.register();

        let start = Instant::now();
        let remaining = drain_upgraded_connections(&counter, Duration::from_millis(200)).await;
        assert_eq!(remaining, 1, "live splice must be reported as force-closed");
        assert!(start.elapsed() >= Duration::from_millis(200));
    }

    #[tokio::test]
    async fn ordinary_http_drain_is_not_blocked_by_live_upgraded_connections() {
        let counter = InFlightCounter::new();
        let idle_state = Arc::new(IdleState::new());
        let tracker = SpliceTrackerHandle::new(SpliceTracker::new(
            idle_state,
            Some(counter.clone()),
        ));
        let _guard = tracker.register();

        let start = Instant::now();
        let remaining = drain_in_flight(&counter, Duration::from_secs(30)).await;
        assert_eq!(remaining, 0, "upgraded connections must be excluded from the HTTP drain");
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "a long-lived websocket must not consume the HTTP shutdown grace period"
        );
    }
}