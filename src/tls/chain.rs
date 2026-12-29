use std::sync::{Arc, Mutex};

use anyhow::{bail, Result};
use rustls::pki_types::CertificateDer;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use tracing::{error, warn};

use super::cert_health::TlsCertHealth;
use super::der;

pub const DEFAULT_MAX_SERVED_CHAIN_CERTS: usize = 3;
pub const MANUAL_BUNDLE_WARN_CERTS: usize = 3;
pub const MAX_SERVED_CHAIN_CERTS_UPPER_BOUND: usize = 16;

pub fn trim_served_chain(
    chain: &[CertificateDer<'static>],
    max_served_chain_certs: usize,
) -> Vec<CertificateDer<'static>> {
    if chain.len() <= 1 {
        return chain.to_vec();
    }
    let mut trimmed = chain.to_vec();
    let mut self_signed_dropped = 0usize;
    while trimmed.len() > 1 && is_self_signed_trust_anchor(&trimmed[trimmed.len() - 1]) {
        trimmed.pop();
        self_signed_dropped += 1;
    }
    if self_signed_dropped > 0 {
        warn!(
            dropped = self_signed_dropped,
            rule = "self-signed trailing trust-anchor",
            chain_len_before = chain.len(),
            chain_len_after = trimmed.len(),
            "served certificate chain trimmed"
        );
    }
    let original_len = trimmed.len();
    if original_len > max_served_chain_certs {
        trimmed.truncate(max_served_chain_certs);
        let truncated = original_len - max_served_chain_certs;
        warn!(
            dropped = truncated,
            rule = "max_served_chain_certs truncation",
            max_served_chain_certs = max_served_chain_certs,
            chain_len_before = chain.len(),
            chain_len_after = trimmed.len(),
            "served certificate chain truncated"
        );
    }
    trimmed
}

fn is_self_signed_trust_anchor(cert: &CertificateDer<'_>) -> bool {
    let Some(fields) = der::parse_certificate_fields(cert.as_ref()) else {
        return false;
    };
    fields.issuer == fields.subject && der::is_ca(cert.as_ref()) == Some(true)
}

#[derive(Debug)]
struct TrimCacheEntry {
    input: Vec<Vec<u8>>,
    output: Arc<CertifiedKey>,
}

#[derive(Debug)]
pub(crate) struct ChainTrimmingCertResolver {
    inner: Arc<dyn ResolvesServerCert>,
    max_served_chain_certs: usize,
    cache: Mutex<Option<TrimCacheEntry>>,
    cert_health: Option<Arc<TlsCertHealth>>,
}

impl ChainTrimmingCertResolver {
    pub(crate) fn with_cert_health(
        inner: Arc<dyn ResolvesServerCert>,
        max_served_chain_certs: usize,
        cert_health: Option<Arc<TlsCertHealth>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner,
            max_served_chain_certs,
            cache: Mutex::new(None),
            cert_health,
        })
    }
}

impl ResolvesServerCert for ChainTrimmingCertResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let resolved = self.inner.resolve(client_hello)?;
        Some(self.process_resolved(resolved))
    }
}

impl ChainTrimmingCertResolver {
    pub(crate) fn process_resolved(&self, resolved: Arc<CertifiedKey>) -> Arc<CertifiedKey> {
        let fingerprint: Vec<Vec<u8>> = resolved.cert.iter().map(|c| c.as_ref().to_vec()).collect();
        let mut cache = self.cache.lock().unwrap();
        if let Some(entry) = cache.as_ref() {
            if entry.input == fingerprint {
                return Arc::clone(&entry.output);
            }
        }
        if let Some(cert_health) = &self.cert_health {
            cert_health.record_leaf_expiry(&resolved.cert);
        }
        let trimmed = trim_served_chain(&resolved.cert, self.max_served_chain_certs);
        let output = if trimmed.len() == resolved.cert.len() {
            Arc::clone(&resolved)
        } else {
            Arc::new(CertifiedKey {
                cert: trimmed,
                key: Arc::clone(&resolved.key),
                ocsp: resolved.ocsp.clone(),
            })
        };
        *cache = Some(TrimCacheEntry {
            input: fingerprint,
            output: Arc::clone(&output),
        });
        output
    }
}

pub(crate) fn validate_manual_bundle(certs: &[CertificateDer<'static>], path: &str) -> Result<()> {
    if certs.len() > 1 && der::is_ca(certs[0].as_ref()) == Some(true) {
        bail!(
            "certificate bundle '{path}': first certificate is a CA certificate; \
             leaf-first ordering is required (put the server leaf first, do not reorder automatically)"
        );
    }
    if certs.len() > MANUAL_BUNDLE_WARN_CERTS {
        warn!(
            path = %path,
            certs = certs.len(),
            expected_max = MANUAL_BUNDLE_WARN_CERTS,
            "manual certificate bundle holds more certificates than the recommended maximum; verify leaf-first ordering and check for extraneous trust anchors"
        );
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExpiryStatus {
    Ok,
    ExpiringSoon { days_remaining: i64 },
    Expired,
}

pub(crate) fn leaf_expiry_status(not_after: i64, now: i64) -> ExpiryStatus {
    let remaining_secs = not_after - now;
    if remaining_secs <= 0 {
        ExpiryStatus::Expired
    } else if remaining_secs <= 7 * 86_400 {
        ExpiryStatus::ExpiringSoon {
            days_remaining: remaining_secs / 86_400,
        }
    } else {
        ExpiryStatus::Ok
    }
}

pub(crate) fn check_leaf_expiry(certs: &[CertificateDer<'static>], path: &str) {
    let Some(leaf) = certs.first() else {
        return;
    };
    let Some(fields) = der::parse_certificate_fields(leaf.as_ref()) else {
        warn!(
            path = %path,
            "unable to parse leaf certificate; expiry unknown"
        );
        return;
    };
    let Some(not_after) = fields.not_after else {
        warn!(
            path = %path,
            "unable to determine leaf certificate expiry (missing or unparseable notAfter)"
        );
        return;
    };
    match leaf_expiry_status(not_after, der::now_unix()) {
        ExpiryStatus::Expired => {
            error!(
                path = %path,
                not_after_secs = not_after,
                "manual-mode leaf certificate has EXPIRED; clients will reject handshakes until the certificate is replaced"
            );
        }
        ExpiryStatus::ExpiringSoon { days_remaining } => {
            warn!(
                path = %path,
                days_remaining = days_remaining,
                "manual-mode leaf certificate expires within 7 days; replace it soon"
            );
        }
        ExpiryStatus::Ok => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair};
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
    use std::sync::Mutex as StdMutex;
    use tracing_subscriber::{layer::Context as LayerContext, prelude::*, Layer, Registry};

    fn ca_params(cn: &str) -> CertificateParams {
        let mut params = CertificateParams::new(vec![format!("{cn}.example.invalid")]).unwrap();
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, cn);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
    }

    fn leaf_params() -> CertificateParams {
        let mut params = CertificateParams::new(vec!["test.local".to_string()]).unwrap();
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, "test.local");
        params.is_ca = IsCa::NoCa;
        params
    }

    fn simple_chain() -> (Vec<CertificateDer<'static>>, Vec<String>) {
        let root_key = KeyPair::generate().unwrap();
        let root = ca_params("Fixture Root").self_signed(&root_key).unwrap();
        let inter_key = KeyPair::generate().unwrap();
        let inter = ca_params("Fixture Intermediate")
            .signed_by(&inter_key, &root, &root_key)
            .unwrap();
        let leaf_key = KeyPair::generate().unwrap();
        let leaf = leaf_params()
            .signed_by(&leaf_key, &inter, &inter_key)
            .unwrap();
        let chain = vec![
            leaf.der().clone(),
            inter.der().clone(),
            root.der().clone(),
            root.der().clone(),
        ];
        (
            chain,
            vec![
                root_key.serialize_pem(),
                inter_key.serialize_pem(),
                leaf_key.serialize_pem(),
            ],
        )
    }

    #[derive(Debug, Default, Clone)]
    struct CapturedEvent {
        level: String,
        fields: Vec<(String, String)>,
    }

    impl CapturedEvent {
        fn field(&self, name: &str) -> Option<&str> {
            self.fields
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        }
        fn field_value(&self, name: &str) -> String {
            self.field(name).unwrap_or("").to_string()
        }
    }

    #[derive(Debug, Clone)]
    struct CaptureLayer {
        events: Arc<StdMutex<Vec<CapturedEvent>>>,
    }

    impl CaptureLayer {
        fn new() -> (Self, Arc<StdMutex<Vec<CapturedEvent>>>) {
            let events = Arc::new(StdMutex::new(Vec::new()));
            (
                Self {
                    events: events.clone(),
                },
                events,
            )
        }
    }

    struct FieldVisitor<'a>(&'a mut CapturedEvent);

    impl tracing::field::Visit for FieldVisitor<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0
                .fields
                .push((field.name().to_string(), format!("{value:?}")));
        }
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0
                .fields
                .push((field.name().to_string(), value.to_string()));
        }
    }

    impl<S: tracing::Subscriber> Layer<S> for CaptureLayer {
        fn on_event(&self, event: &tracing::Event<'_>, _ctx: LayerContext<'_, S>) {
            let mut record = CapturedEvent {
                level: event.metadata().level().to_string(),
                ..Default::default()
            };
            event.record(&mut FieldVisitor(&mut record));
            self.events.lock().unwrap().push(record);
        }
    }

    fn capture_events<F: FnOnce()>(body: F) -> Vec<CapturedEvent> {
        let (layer, events) = CaptureLayer::new();
        let subscriber = Registry::default().with(layer);
        tracing::subscriber::with_default(subscriber, body);
        let guard = events.lock().unwrap();
        guard.clone()
    }

    fn generate_diagnostic_chain() -> (Vec<CertificateDer<'static>>, Vec<CertificateDer<'static>>) {
        let root2_key = KeyPair::generate().unwrap();
        let root2 = ca_params("Fixture Root X2")
            .self_signed(&root2_key)
            .unwrap();

        let root1_params = ca_params("Fixture Root YE");
        let root1_key = KeyPair::generate().unwrap();
        let root1 = root1_params.clone().self_signed(&root1_key).unwrap();
        let root1_cross = root1_params
            .signed_by(&root1_key, &root2, &root2_key)
            .unwrap();

        let inter_key = KeyPair::generate().unwrap();
        let inter = ca_params("Fixture Intermediate")
            .signed_by(&inter_key, &root1_cross, &root1_key)
            .unwrap();

        let leaf_key = KeyPair::generate().unwrap();
        let leaf = leaf_params()
            .signed_by(&leaf_key, &inter, &inter_key)
            .unwrap();

        let chain = vec![
            leaf.der().clone(),
            inter.der().clone(),
            root1_cross.der().clone(),
            root2.der().clone(),
        ];
        let anchors = vec![root2.der().clone(), root1.der().clone()];
        (chain, anchors)
    }

    #[test]
    fn trim_drops_trailing_self_signed_copy() {
        let (chain, _) = simple_chain();
        let trimmed = trim_served_chain(&chain, 10);
        assert_eq!(trimmed.len(), 2);
        assert_eq!(trimmed[0], chain[0]);
        assert_eq!(trimmed[1], chain[1]);
    }

    #[test]
    fn trim_diagnostics_shape_drops_self_signed_root_keeps_cross_signed() {
        let (chain, _) = generate_diagnostic_chain();
        let trimmed = trim_served_chain(&chain, DEFAULT_MAX_SERVED_CHAIN_CERTS);
        assert_eq!(trimmed.len(), 3);
        assert_eq!(trimmed[0], chain[0]);
        assert_eq!(trimmed[1], chain[1]);
        assert_eq!(trimmed[2], chain[2]);
    }

    #[test]
    fn trim_respects_max_served_chain_certs() {
        let (chain, _) = generate_diagnostic_chain();
        let trimmed = trim_served_chain(&chain, 2);
        assert_eq!(trimmed.len(), 2);
        assert_eq!(trimmed[0], chain[0]);
        assert_eq!(trimmed[1], chain[1]);
    }

    #[test]
    fn trim_single_cert_unchanged() {
        let (chain, _) = simple_chain();
        let trimmed = trim_served_chain(&chain[..1], 3);
        assert_eq!(trimmed.len(), 1);
        assert_eq!(trimmed[0], chain[0]);
    }

    #[test]
    fn trim_no_drop_is_silent() {
        let (chain, _) = generate_diagnostic_chain();
        let events = capture_events(|| {
            let trimmed = trim_served_chain(&chain[..2], 5);
            assert_eq!(trimmed.len(), 2);
        });
        assert!(events.is_empty());
    }

    #[test]
    fn trim_self_signed_drop_warns_with_counts() {
        let (chain, _) = generate_diagnostic_chain();
        let events = capture_events(|| {
            let trimmed = trim_served_chain(&chain, DEFAULT_MAX_SERVED_CHAIN_CERTS);
            assert_eq!(trimmed.len(), 3);
        });
        let warn = expect_warn_event(&events);
        assert_eq!(
            warn.field_value("rule"),
            "self-signed trailing trust-anchor"
        );
        assert_eq!(warn.field_value("dropped"), "1");
        assert_eq!(warn.field_value("chain_len_before"), "4");
        assert_eq!(warn.field_value("chain_len_after"), "3");
    }

    #[test]
    fn trim_truncation_warns_with_counts() {
        let (chain, _) = simple_chain();
        let events = capture_events(|| {
            let trimmed = trim_served_chain(&chain, 1);
            assert_eq!(trimmed.len(), 1);
        });
        assert!(events
            .iter()
            .any(|e| e.level == "WARN"
                && e.field_value("rule") == "max_served_chain_certs truncation"));
    }

    fn expect_warn_event(events: &[CapturedEvent]) -> CapturedEvent {
        events
            .iter()
            .find(|e| e.level == "WARN")
            .expect("expected a WARN event")
            .clone()
    }

    #[test]
    fn leaf_expiry_status_boundaries() {
        let now = 1_800_000_000;
        assert_eq!(leaf_expiry_status(now - 1, now), ExpiryStatus::Expired);
        assert_eq!(leaf_expiry_status(now, now), ExpiryStatus::Expired);
        assert_eq!(
            leaf_expiry_status(now + 86_400, now),
            ExpiryStatus::ExpiringSoon { days_remaining: 1 }
        );
        assert_eq!(
            leaf_expiry_status(now + 7 * 86_400, now),
            ExpiryStatus::ExpiringSoon { days_remaining: 7 }
        );
        assert_eq!(
            leaf_expiry_status(now + 7 * 86_400 + 1, now),
            ExpiryStatus::Ok
        );
    }

    #[test]
    fn check_leaf_expiry_expired_logs_error() {
        let (chain, _) = generate_expired_leaf_chain();
        let events = capture_events(|| {
            check_leaf_expiry(&chain, "/tmp/cert.pem");
        });
        let err = events
            .iter()
            .find(|e| e.level == "ERROR")
            .expect("expected an ERROR event");
        assert_eq!(err.field_value("path"), "/tmp/cert.pem");
    }

    #[test]
    fn check_leaf_expiry_long_valid_logs_nothing() {
        let (chain, _) = generate_diagnostic_chain();
        let events = capture_events(|| {
            check_leaf_expiry(&chain, "/tmp/cert.pem");
        });
        assert!(events.is_empty());
    }

    fn generate_expired_leaf_chain() -> (Vec<CertificateDer<'static>>, Vec<String>) {
        let root_key = KeyPair::generate().unwrap();
        let root = ca_params("Fixture Root").self_signed(&root_key).unwrap();
        let mut expired_params = leaf_params();
        expired_params.not_after = rcgen::date_time_ymd(2020, 1, 1);
        let leaf_key = KeyPair::generate().unwrap();
        let leaf = expired_params
            .signed_by(&leaf_key, &root, &root_key)
            .unwrap();
        (
            vec![leaf.der().clone(), root.der().clone()],
            vec![leaf_key.serialize_pem()],
        )
    }

    #[test]
    fn validate_manual_bundle_rejects_ca_first() {
        let (chain, _) = simple_chain();
        let bundle = vec![chain[2].clone(), chain[0].clone()];
        let err = validate_manual_bundle(&bundle, "cert.pem").unwrap_err();
        assert!(err.to_string().contains("CA certificate"));
        assert!(err.to_string().contains("leaf-first"));
    }

    #[test]
    fn validate_manual_bundle_accepts_leaf_first() {
        let (chain, _) = simple_chain();
        validate_manual_bundle(&chain[..2], "cert.pem").unwrap();
    }

    #[test]
    fn validate_manual_bundle_oversized_warns() {
        let (chain, _) = generate_diagnostic_chain();
        let events = capture_events(|| {
            validate_manual_bundle(&chain, "cert.pem").unwrap();
        });
        assert!(events.iter().any(|e| e.level == "WARN"));
    }

    #[test]
    fn resolver_trims_and_caches() {
        let (chain, _) = generate_diagnostic_chain();
        let fresh_key = KeyPair::generate().unwrap();
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(fresh_key.serialize_der()));
        let signing_key = crate::tls::config::crypto_provider()
            .key_provider
            .load_private_key(key)
            .unwrap();
        let resolved = Arc::new(CertifiedKey::new(chain.clone(), signing_key));
        let wrapper = ChainTrimmingCertResolver {
            inner: Arc::new(NoopResolver),
            max_served_chain_certs: DEFAULT_MAX_SERVED_CHAIN_CERTS,
            cache: Mutex::new(None),
            cert_health: None,
        };
        let out1 = wrapper.process_resolved(Arc::clone(&resolved));
        assert_eq!(out1.cert.len(), 3);
        let out2 = wrapper.process_resolved(Arc::clone(&resolved));
        assert!(std::sync::Arc::ptr_eq(&out1, &out2));
        let out3 = wrapper.process_resolved(Arc::new(CertifiedKey {
            cert: resolved.cert[..2].to_vec(),
            key: resolved.key.clone(),
            ocsp: None,
        }));
        assert_eq!(out3.cert.len(), 2);
    }

    #[derive(Debug)]
    struct NoopResolver;

    impl ResolvesServerCert for NoopResolver {
        fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
            None
        }
    }
}
