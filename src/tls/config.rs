use std::sync::Arc;

use anyhow::{bail, Context, Result};
use rustls::crypto::aws_lc_rs::cipher_suite;
use rustls::crypto::aws_lc_rs::{default_provider, kx_group};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::version::{TLS12, TLS13};
use rustls::ServerConfig;
use rustls::SupportedCipherSuite;

use super::cert_health::TlsCertHealth;
use super::chain::{check_leaf_expiry, trim_served_chain, validate_manual_bundle};
static RESTRICTED_CIPHER_SUITES: &[SupportedCipherSuite] = &[
    cipher_suite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
    cipher_suite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
    cipher_suite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
    cipher_suite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
    cipher_suite::TLS13_AES_128_GCM_SHA256,
    cipher_suite::TLS13_AES_256_GCM_SHA384,
    cipher_suite::TLS13_CHACHA20_POLY1305_SHA256,
];

pub(crate) fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    let provider = default_provider();
    Arc::new(rustls::crypto::CryptoProvider {
        cipher_suites: RESTRICTED_CIPHER_SUITES.to_vec(),
        kx_groups: vec![kx_group::X25519, kx_group::SECP256R1, kx_group::SECP384R1],
        ..provider
    })
}

pub fn load_certs(path: &str) -> Result<Vec<CertificateDer<'static>>> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(path)
        .with_context(|| format!("failed to open certificate file: {path}"))?
        .collect::<Result<_, _>>()
        .with_context(|| format!("failed to parse certificate file: {path}"))?;
    if certs.is_empty() {
        bail!("no certificates found in {path}");
    }
    validate_manual_bundle(&certs, path)?;
    check_leaf_expiry(&certs, path);
    Ok(certs)
}

pub fn load_private_key(path: &str) -> Result<PrivateKeyDer<'static>> {
    let key = PrivateKeyDer::from_pem_file(path)
        .with_context(|| format!("failed to parse private key file: {path}"))?;
    Ok(key)
}

pub fn build_manual_server_config(
    cert_path: &str,
    key_path: &str,
    max_served_chain_certs: usize,
    cert_health: &TlsCertHealth,
) -> Result<ServerConfig> {
    let certs = load_certs(cert_path)?;
    let key = load_private_key(key_path)?;

    cert_health.record_leaf_expiry(&certs);
    build_server_config(certs, key, max_served_chain_certs)
}

pub fn build_manual_server_config_from_certs(
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    max_served_chain_certs: usize,
) -> Result<ServerConfig> {
    build_server_config(certs, key, max_served_chain_certs)
}

fn build_server_config(
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    max_served_chain_certs: usize,
) -> Result<ServerConfig> {
    let trimmed = trim_served_chain(&certs, max_served_chain_certs);
    let provider = crypto_provider();
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS12, &TLS13])
        .with_context(|| "failed to set protocol versions")?
        .with_no_client_auth()
        .with_single_cert(trimmed, key)
        .with_context(|| "failed to configure certificate/key pair")?;

    let mut config = config;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{
        BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair,
    };
    use rustls::pki_types::PrivatePkcs8KeyDer;

    use crate::tls::chain::DEFAULT_MAX_SERVED_CHAIN_CERTS;

    fn generate_test_cert(domain: &str) -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>) {
        let mut params =
            CertificateParams::new(vec![domain.to_string()]).expect("failed to create cert params");
        params.is_ca = IsCa::NoCa;
        let key_pair = KeyPair::generate().expect("failed to generate key pair");
        let cert = params
            .self_signed(&key_pair)
            .expect("failed to self-sign cert");
        let cert_der = cert.der().clone();
        let key_der = key_pair.serialize_der();
        let private_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));
        (vec![cert_der], private_key)
    }

    fn generate_test_cert_pem(domain: &str) -> (String, String) {
        let mut params =
            CertificateParams::new(vec![domain.to_string()]).expect("failed to create cert params");
        params.is_ca = IsCa::NoCa;
        let key_pair = KeyPair::generate().expect("failed to generate key pair");
        let cert = params
            .self_signed(&key_pair)
            .expect("failed to self-sign cert");
        let cert_pem = cert.pem();
        let key_pem = key_pair.serialize_pem();
        (cert_pem, key_pem)
    }

    #[test]
    fn test_build_manual_server_config() {
        let (certs, key) = generate_test_cert("test.example.com");
        let provider = crypto_provider();
        let config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS12, &TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .unwrap();
        assert!(!config.ignore_client_order);
    }

    #[test]
    fn test_load_certs_from_pem() {
        let dir = tempfile::tempdir().unwrap();
        let (cert_pem, _) = generate_test_cert_pem("test.example.com");
        let cert_path = dir.path().join("cert.pem");
        std::fs::write(&cert_path, cert_pem).unwrap();
        let certs = load_certs(cert_path.to_str().unwrap()).unwrap();
        assert_eq!(certs.len(), 1);
    }

    #[test]
    fn test_load_private_key_from_pem() {
        let dir = tempfile::tempdir().unwrap();
        let (_, key_pem) = generate_test_cert_pem("test.example.com");
        let key_path = dir.path().join("key.pem");
        std::fs::write(&key_path, key_pem).unwrap();
        let key = load_private_key(key_path.to_str().unwrap()).unwrap();
        assert!(matches!(key, PrivateKeyDer::Pkcs8(_)));
    }

    #[test]
    fn test_build_manual_server_config_from_files() {
        let dir = tempfile::tempdir().unwrap();
        let (cert_pem, key_pem) = generate_test_cert_pem("test.example.com");
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        std::fs::write(&cert_path, &cert_pem).unwrap();
        std::fs::write(&key_path, &key_pem).unwrap();
        let config = build_manual_server_config(
            cert_path.to_str().unwrap(),
            key_path.to_str().unwrap(),
            DEFAULT_MAX_SERVED_CHAIN_CERTS,
            &TlsCertHealth::new(),
        )
        .unwrap();
        assert!(!config.ignore_client_order);
    }

    #[test]
    fn test_cipher_suite_restriction() {
        let provider = crypto_provider();
        assert_eq!(provider.cipher_suites.len(), 7);

        let cipher_suites: Vec<String> = provider
            .cipher_suites
            .iter()
            .map(|cs| format!("{cs:?}"))
            .collect();

        assert!(cipher_suites
            .iter()
            .any(|cs| cs.contains("AES_256_GCM_SHA384")));
        assert!(cipher_suites
            .iter()
            .any(|cs| cs.contains("AES_128_GCM_SHA256")));
        assert!(cipher_suites
            .iter()
            .any(|cs| cs.contains("CHACHA20_POLY1305_SHA256")));
        assert!(cipher_suites
            .iter()
            .any(|cs| cs.contains("ECDHE_ECDSA_WITH_AES_256_GCM_SHA384")));
        assert!(cipher_suites
            .iter()
            .any(|cs| cs.contains("ECDHE_ECDSA_WITH_AES_128_GCM_SHA256")));
        assert!(cipher_suites
            .iter()
            .any(|cs| cs.contains("ECDHE_RSA_WITH_AES_256_GCM_SHA384")));
        assert!(cipher_suites
            .iter()
            .any(|cs| cs.contains("ECDHE_RSA_WITH_AES_128_GCM_SHA256")));
    }

    #[test]
    fn test_no_chacha20_for_tls12() {
        let provider = crypto_provider();
        let tls12_chacha = provider.cipher_suites.iter().any(|cs| {
            let dbg = format!("{cs:?}");
            dbg.contains("ECDHE") && dbg.contains("CHACHA20")
        });
        assert!(
            !tls12_chacha,
            "TLS 1.2 ChaCha20 suites should not be present"
        );
    }

    #[test]
    fn test_protocol_versions_configured() {
        let (certs, key) = generate_test_cert("test.example.com");
        let provider = crypto_provider();
        let _config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS12, &TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .unwrap();
    }

    #[test]
    fn test_load_certs_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("empty.pem");
        std::fs::write(&cert_path, "").unwrap();
        let result = load_certs(cert_path.to_str().unwrap());
        assert!(result.is_err());
    }

    #[test]
    fn test_load_certs_nonexistent_file() {
        let result = load_certs("/nonexistent/path/cert.pem");
        assert!(result.is_err());
    }

    #[test]
    fn test_load_private_key_nonexistent_file() {
        let result = load_private_key("/nonexistent/path/key.pem");
        assert!(result.is_err());
    }

    fn generate_ca_and_leaf_pem() -> (String, String) {
        let ca_key = KeyPair::generate().expect("key");
        let mut ca_params =
            CertificateParams::new(vec!["ca.example.invalid".to_string()]).expect("params");
        ca_params.distinguished_name = DistinguishedName::new();
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "Test CA");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_cert = ca_params.self_signed(&ca_key).expect("ca cert");

        let leaf_key = KeyPair::generate().expect("key");
        let mut leaf_params =
            CertificateParams::new(vec!["test.local".to_string()]).expect("params");
        leaf_params.distinguished_name = DistinguishedName::new();
        leaf_params
            .distinguished_name
            .push(DnType::CommonName, "test.local");
        leaf_params.is_ca = IsCa::NoCa;
        let leaf_cert = leaf_params
            .signed_by(&leaf_key, &ca_cert, &ca_key)
            .expect("leaf");
        (
            format!("{}{}", ca_cert.pem(), leaf_cert.pem()),
            ca_key.serialize_pem(),
        )
    }

    #[test]
    fn test_load_certs_rejects_ca_first_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let (bundle, _) = generate_ca_and_leaf_pem();
        let cert_path = dir.path().join("bundle.pem");
        std::fs::write(&cert_path, bundle).unwrap();
        let result = load_certs(cert_path.to_str().unwrap());
        let err = result.expect_err("CA-first bundle must be rejected");
        assert!(err.to_string().contains("CA certificate"));
        assert!(err.to_string().contains("leaf-first"));
    }

    #[test]
    fn test_load_certs_accepts_leaf_first_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let (bundle, _) = generate_ca_and_leaf_pem();
        let (ca_pem, rest) = bundle.split_at(bundle.find("-----END CERTIFICATE-----").unwrap() + "-----END CERTIFICATE-----".len());
        let cert_path = dir.path().join("bundle.pem");
        std::fs::write(&cert_path, format!("{rest}{ca_pem}")).unwrap();
        let certs = load_certs(cert_path.to_str().unwrap()).unwrap();
        assert_eq!(certs.len(), 2);
    }

    #[test]
    fn test_build_manual_server_config_from_certs_default() {
        let (certs, key) = generate_test_cert("test.example.com");
        let config = build_manual_server_config_from_certs(
            certs,
            key,
            DEFAULT_MAX_SERVED_CHAIN_CERTS,
        )
        .unwrap();
        assert!(!config.ignore_client_order);
    }
}
