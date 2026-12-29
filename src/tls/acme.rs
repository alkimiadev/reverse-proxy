use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use rustls_acme::caches::DirCache;
use rustls_acme::{AcmeConfig, AcmeState, EventError, EventOk, ResolvesServerCertAcme};
use tracing::{error, info, warn};

use super::cert_health::TlsCertHealth;
use crate::shutdown::GracefulShutdown;

const LETS_ENCRYPT_PRODUCTION_DIRECTORY: &str = "https://acme-v02.api.letsencrypt.org/directory";
const LETS_ENCRYPT_STAGING_DIRECTORY: &str =
    "https://acme-staging-v02.api.letsencrypt.org/directory";

pub struct AcmeTlsConfig {
    pub domains: Vec<String>,
    pub cache_dir: PathBuf,
    pub directory: String,
    pub contact: Vec<String>,
}

pub struct AcmeTlsSetup {
    pub resolver: Arc<ResolvesServerCertAcme>,
    pub state: AcmeState<std::io::Error, std::io::Error>,
}

impl AcmeTlsConfig {
    pub fn setup(self) -> Result<AcmeTlsSetup> {
        let directory_url = match self.directory.as_str() {
            "production" => LETS_ENCRYPT_PRODUCTION_DIRECTORY.to_string(),
            "staging" => LETS_ENCRYPT_STAGING_DIRECTORY.to_string(),
            other => other.to_string(),
        };

        let acme_config = AcmeConfig::new(self.domains.clone())
            .cache(DirCache::new(self.cache_dir.clone()))
            .directory(&directory_url)
            .contact(self.contact.iter().map(|c| c.as_str()));

        let state = acme_config.state();
        let resolver = state.resolver();

        info!(
            domains = ?self.domains,
            cache_dir = %self.cache_dir.display(),
            directory = %directory_url,
            "ACME state machine created"
        );

        Ok(AcmeTlsSetup { resolver, state })
    }

    #[cfg(test)]
    pub fn directory_url(&self) -> &str {
        match self.directory.as_str() {
            "production" => LETS_ENCRYPT_PRODUCTION_DIRECTORY,
            "staging" => LETS_ENCRYPT_STAGING_DIRECTORY,
            other => other,
        }
    }
}

pub fn spawn_acme_state(
    state: AcmeState<std::io::Error, std::io::Error>,
    domains: Vec<String>,
    cert_health: Arc<TlsCertHealth>,
    shutdown: Arc<GracefulShutdown>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        use futures::StreamExt;
        let mut state = state;
        cert_health.set_renewal_active(true);
        let mut shutdown_rx = shutdown.subscribe();
        loop {
            tokio::select! {
                event = state.next() => {
                    match event {
                        Some(Ok(event)) => match event {
                            EventOk::DeployedCachedCert => {
                                cert_health.record_acme_event("deployed_cached_cert");
                                info!(
                                    domains = ?domains,
                                    "ACME: deployed cached certificate"
                                );
                            }
                            EventOk::DeployedNewCert => {
                                cert_health.record_acme_event("deployed_new_cert");
                                info!(
                                    domains = ?domains,
                                    "ACME: deployed new certificate"
                                );
                            }
                            EventOk::CertCacheStore => {
                                cert_health.record_acme_event("cert_cache_store");
                                info!(
                                    domains = ?domains,
                                    "ACME: certificate stored to cache"
                                );
                            }
                            EventOk::AccountCacheStore => {
                                cert_health.record_acme_event("account_cache_store");
                                info!(
                                    domains = ?domains,
                                    "ACME: account stored to cache"
                                );
                            }
                        },
                        Some(Err(err)) => match &err {
                            EventError::CertCacheLoad(e) => {
                                cert_health.record_acme_error("cert_cache_load");
                                error!(
                                    domains = ?domains,
                                    error = ?e,
                                    "ACME: certificate cache load failed"
                                );
                            }
                            EventError::AccountCacheLoad(e) => {
                                cert_health.record_acme_error("account_cache_load");
                                error!(
                                    domains = ?domains,
                                    error = ?e,
                                    "ACME: account cache load failed"
                                );
                            }
                            EventError::CertCacheStore(e) => {
                                cert_health.record_acme_error("cert_cache_store");
                                warn!(
                                    domains = ?domains,
                                    error = ?e,
                                    "ACME: certificate cache store failed"
                                );
                            }
                            EventError::AccountCacheStore(e) => {
                                cert_health.record_acme_error("account_cache_store");
                                warn!(
                                    domains = ?domains,
                                    error = ?e,
                                    "ACME: account cache store failed"
                                );
                            }
                            EventError::CachedCertParse(e) => {
                                cert_health.record_acme_error("cached_cert_parse");
                                error!(
                                    domains = ?domains,
                                    error = ?e,
                                    "ACME: cached certificate parse failed"
                                );
                            }
                            EventError::Order(e) => {
                                cert_health.record_acme_error("order");
                                warn!(
                                    domains = ?domains,
                                    error = ?e,
                                    "ACME: certificate order failed, will retry"
                                );
                            }
                            EventError::NewCertParse(e) => {
                                cert_health.record_acme_error("new_cert_parse");
                                error!(
                                    domains = ?domains,
                                    error = ?e,
                                    "ACME: new certificate parse failed"
                                );
                            }
                        },
                        None => {
                            handle_renewal_stream_end(&cert_health, &domains);
                            break;
                        }
                    }
                }
                _ = shutdown_rx.changed() => {
                    info!(
                        domains = ?domains,
                        "ACME: state machine shutting down"
                    );
                    cert_health.set_renewal_active(false);
                    break;
                }
            }
        }
    })
}

pub fn handle_renewal_stream_end(cert_health: &TlsCertHealth, domains: &[String]) {
    cert_health.mark_renewal_stopped();
    error!(
        domains = ?domains,
        "ACME renewal stream ended unexpectedly; certificate renewal has stopped and will not resume until the process is restarted"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_acme_config_production_directory() {
        let config = AcmeTlsConfig {
            domains: vec!["example.com".to_string()],
            cache_dir: PathBuf::from("/tmp/test-cache"),
            directory: "production".to_string(),
            contact: vec![],
        };
        assert_eq!(config.directory_url(), LETS_ENCRYPT_PRODUCTION_DIRECTORY);
    }

    #[test]
    fn test_acme_config_staging_directory() {
        let config = AcmeTlsConfig {
            domains: vec!["example.com".to_string()],
            cache_dir: PathBuf::from("/tmp/test-cache"),
            directory: "staging".to_string(),
            contact: vec![],
        };
        assert_eq!(config.directory_url(), LETS_ENCRYPT_STAGING_DIRECTORY);
    }

    #[test]
    fn test_acme_config_custom_directory() {
        let custom_url = "https://custom-acme.example.com/directory";
        let config = AcmeTlsConfig {
            domains: vec!["example.com".to_string()],
            cache_dir: PathBuf::from("/tmp/test-cache"),
            directory: custom_url.to_string(),
            contact: vec![],
        };
        assert_eq!(config.directory_url(), custom_url);
    }

    #[test]
    fn test_acme_config_multiple_domains() {
        let config = AcmeTlsConfig {
            domains: vec!["git.alk.dev".to_string(), "alk.dev".to_string()],
            cache_dir: PathBuf::from("/var/lib/reverse-proxy/acme-cache"),
            directory: "production".to_string(),
            contact: vec!["mailto:admin@alk.dev".to_string()],
        };
        assert_eq!(config.domains.len(), 2);
        assert_eq!(config.directory_url(), LETS_ENCRYPT_PRODUCTION_DIRECTORY);
    }

    #[test]
    fn test_acme_setup_creates_resolver() {
        let temp_dir = tempfile::tempdir().expect("failed to create temp dir");
        let config = AcmeTlsConfig {
            domains: vec!["test.example.com".to_string()],
            cache_dir: temp_dir.path().to_path_buf(),
            directory: "staging".to_string(),
            contact: vec!["mailto:admin@example.com".to_string()],
        };
        let setup = config.setup().expect("setup should succeed");
        assert!(Arc::strong_count(&setup.resolver) >= 1);
    }

    #[derive(Debug, Default, Clone)]
    struct CapturedEvent {
        level: String,
        message: String,
    }

    struct MessageVisitor<'a>(&'a mut CapturedEvent);

    impl tracing::field::Visit for MessageVisitor<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.0.message = format!("{value:?}");
            }
        }
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            if field.name() == "message" {
                self.0.message = value.to_string();
            }
        }
    }

    #[derive(Debug, Clone)]
    struct CaptureLayer {
        events: Arc<std::sync::Mutex<Vec<CapturedEvent>>>,
    }

    impl CaptureLayer {
        fn new() -> (Self, Arc<std::sync::Mutex<Vec<CapturedEvent>>>) {
            let events = Arc::new(std::sync::Mutex::new(Vec::new()));
            (
                Self {
                    events: events.clone(),
                },
                events,
            )
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CaptureLayer {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut record = CapturedEvent {
                level: event.metadata().level().to_string(),
                ..Default::default()
            };
            event.record(&mut MessageVisitor(&mut record));
            self.events.lock().unwrap().push(record);
        }
    }

    fn capture_events<F: FnOnce()>(body: F) -> Vec<CapturedEvent> {
        use tracing_subscriber::layer::SubscriberExt;
        let (layer, events) = CaptureLayer::new();
        let subscriber = tracing_subscriber::Registry::default().with(layer);
        tracing::subscriber::with_default(subscriber, body);
        let guard = events.lock().unwrap();
        guard.clone()
    }

    #[test]
    fn renewal_stream_end_logs_error_and_flips_lasting_state() {
        let cert_health = TlsCertHealth::new();
        cert_health.set_renewal_active(true);
        let domains = vec!["git.example.com".to_string()];

        let events = capture_events(|| {
            handle_renewal_stream_end(&cert_health, &domains);
        });

        assert!(
            events
                .iter()
                .any(|e| e.level == "ERROR" && e.message.contains("renewal has stopped")),
            "expected an ERROR event with explicit renewal-stopped wording, got: {events:?}"
        );
        assert!(!cert_health.renewal_active());
    }

    #[test]
    fn acme_events_and_errors_are_recorded_in_state() {
        let cert_health = TlsCertHealth::new();
        cert_health.set_renewal_active(true);
        cert_health.record_acme_event("deployed_new_cert");
        assert!(cert_health.last_acme_event().is_some());
        assert!(cert_health.last_acme_error().is_none());
        assert!(cert_health.renewal_active());
        cert_health.record_acme_error("order");
        assert_eq!(cert_health.last_acme_error().unwrap().kind, "order");
    }
}
