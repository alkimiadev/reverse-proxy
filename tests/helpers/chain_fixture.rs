use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair};
use rustls::pki_types::CertificateDer;

pub struct DiagnosticChainFixture {
    pub chain: Vec<CertificateDer<'static>>,
    pub chain_pem: String,
    pub root_x2_anchor: CertificateDer<'static>,
    pub root_ye_anchor: CertificateDer<'static>,
    pub leaf_key_der: Vec<u8>,
}

fn ca_params(cn: &str) -> CertificateParams {
    let mut params = CertificateParams::new(vec![format!("{cn}.example.invalid")]).unwrap();
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, cn);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params
}

pub fn leaf_params() -> CertificateParams {
    let mut params = CertificateParams::new(vec!["test.local".to_string()]).unwrap();
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, "test.local");
    params.is_ca = IsCa::NoCa;
    params
}

pub fn generate_ca_and_leaf_pem() -> (String, String) {
    let ca_key = KeyPair::generate().unwrap();
    let ca_cert = ca_params("CA Fixture").self_signed(&ca_key).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let leaf_cert = leaf_params()
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .unwrap();
    (
        format!("{}{}", leaf_cert.pem(), ca_cert.pem()),
        ca_key.serialize_pem(),
    )
}

pub fn expired_leaf_pem() -> (String, String) {
    let ca_key = KeyPair::generate().unwrap();
    let ca_cert = ca_params("Expiry CA").self_signed(&ca_key).unwrap();
    let mut expired_params = leaf_params();
    expired_params.not_after = rcgen::date_time_ymd(2020, 1, 1);
    let leaf_key = KeyPair::generate().unwrap();
    let leaf_cert = expired_params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .unwrap();
    (leaf_cert.pem(), leaf_key.serialize_pem())
}

pub fn expiring_soon_leaf_pem() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let days = (secs / 86_400) as i64;
    let (y, m, d) = days_to_civil(days + 3);
    let ca_key = KeyPair::generate().unwrap();
    let ca_cert = ca_params("Soon CA").self_signed(&ca_key).unwrap();
    let mut leaf_params = leaf_params();
    leaf_params.not_after = rcgen::date_time_ymd(y as i32, m as u8, d as u8);
    let leaf_key = KeyPair::generate().unwrap();
    leaf_params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .unwrap()
        .pem()
}

fn days_to_civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

pub fn generate_diagnostic_chain() -> DiagnosticChainFixture {
    let root_x2_key = KeyPair::generate().unwrap();
    let root_x2 = ca_params("Fixture Root X2")
        .self_signed(&root_x2_key)
        .unwrap();

    let root_ye_params = ca_params("Fixture Root YE");
    let root_ye_key = KeyPair::generate().unwrap();
    let root_ye = root_ye_params.clone().self_signed(&root_ye_key).unwrap();
    let root_ye_cross = root_ye_params
        .signed_by(&root_ye_key, &root_x2, &root_x2_key)
        .unwrap();

    let inter_key = KeyPair::generate().unwrap();
    let inter = ca_params("Fixture Intermediate")
        .signed_by(&inter_key, &root_ye_cross, &root_ye_key)
        .unwrap();

    let leaf_key = KeyPair::generate().unwrap();
    let leaf = leaf_params()
        .signed_by(&leaf_key, &inter, &inter_key)
        .unwrap();

    DiagnosticChainFixture {
        chain: vec![
            leaf.der().clone(),
            inter.der().clone(),
            root_ye_cross.der().clone(),
            root_x2.der().clone(),
        ],
        chain_pem: format!(
            "{}{}{}{}",
            leaf.pem(),
            inter.pem(),
            root_ye_cross.pem(),
            root_x2.pem()
        ),
        root_x2_anchor: root_x2.der().clone(),
        root_ye_anchor: root_ye.der().clone(),
        leaf_key_der: leaf_key.serialize_der(),
    }
}
