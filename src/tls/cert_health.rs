use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;
use rustls::pki_types::CertificateDer;
use serde::Serialize;

use super::der;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AcmeEventInfo {
    pub kind: String,
    pub timestamp_secs: i64,
}

#[derive(Debug, Default)]
pub struct TlsCertHealth {
    leaf_not_after: ArcSwap<Option<i64>>,
    renewal_active: AtomicBool,
    last_acme_event: Mutex<Option<AcmeEventInfo>>,
    last_acme_error: Mutex<Option<AcmeEventInfo>>,
}

impl TlsCertHealth {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_leaf_expiry(&self, certs: &[CertificateDer<'static>]) {
        let not_after = certs
            .first()
            .and_then(|leaf| der::parse_certificate_fields(leaf.as_ref()))
            .and_then(|fields| fields.not_after);
        self.set_leaf_not_after(not_after);
    }

    pub fn set_leaf_not_after(&self, not_after: Option<i64>) {
        self.leaf_not_after.store(Arc::new(not_after));
    }

    pub fn record_acme_event(&self, kind: &str) {
        let info = AcmeEventInfo {
            kind: kind.to_string(),
            timestamp_secs: der::now_unix(),
        };
        *self.last_acme_event.lock().unwrap() = Some(info);
    }

    pub fn record_acme_error(&self, kind: &str) {
        let info = AcmeEventInfo {
            kind: kind.to_string(),
            timestamp_secs: der::now_unix(),
        };
        *self.last_acme_error.lock().unwrap() = Some(info);
    }

    pub fn set_renewal_active(&self, active: bool) {
        self.renewal_active.store(active, Ordering::SeqCst);
    }

    pub fn mark_renewal_stopped(&self) {
        self.renewal_active.store(false, Ordering::SeqCst);
    }

    pub fn days_to_expiry(&self) -> Option<i64> {
        (**self.leaf_not_after.load()).map(|not_after| (not_after - der::now_unix()) / 86_400)
    }

    pub fn last_acme_event(&self) -> Option<AcmeEventInfo> {
        self.last_acme_event.lock().unwrap().clone()
    }

    pub fn last_acme_error(&self) -> Option<AcmeEventInfo> {
        self.last_acme_error.lock().unwrap().clone()
    }

    pub fn renewal_active(&self) -> bool {
        self.renewal_active.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use rcgen::{CertificateParams, KeyPair};

    use super::*;

    #[test]
    fn record_leaf_expiry_sets_days_to_expiry() {
        let health = TlsCertHealth::new();
        let mut params = CertificateParams::new(vec!["test.local".to_string()]).unwrap();
        params.not_after = rcgen::date_time_ymd(2090, 6, 15);
        let key = KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        health.record_leaf_expiry(&[cert.der().clone()]);
        let expected = (3_801_168_000 - der::now_unix()) / 86_400;
        assert_eq!(health.days_to_expiry(), Some(expected));
    }

    #[test]
    fn days_to_expiry_none_when_unknown() {
        let health = TlsCertHealth::new();
        assert_eq!(health.days_to_expiry(), None);
        assert!(!health.renewal_active());
        assert!(health.last_acme_event().is_none());
        assert!(health.last_acme_error().is_none());
    }

    #[test]
    fn record_event_and_error_snapshot() {
        let health = TlsCertHealth::new();
        health.record_acme_event("deployed_new_cert");
        health.record_acme_error("order");
        health.set_renewal_active(true);
        assert_eq!(health.last_acme_event().unwrap().kind, "deployed_new_cert");
        assert_eq!(health.last_acme_error().unwrap().kind, "order");
        assert!(health.last_acme_event().unwrap().timestamp_secs > 0);
        assert!(health.renewal_active());
    }

    #[test]
    fn mark_renewal_stopped_flips_lasting_state() {
        let health = TlsCertHealth::new();
        health.set_renewal_active(true);
        assert!(health.renewal_active());
        health.mark_renewal_stopped();
        assert!(!health.renewal_active());
    }

    #[test]
    fn record_leaf_expiry_ignores_garbage() {
        let health = TlsCertHealth::new();
        health.record_leaf_expiry(&[]);
        assert_eq!(health.days_to_expiry(), None);
    }
}
