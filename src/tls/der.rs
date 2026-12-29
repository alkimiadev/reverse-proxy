use std::time::UNIX_EPOCH;

#[derive(Debug, PartialEq)]
pub(crate) struct Tlv<'a> {
    pub tag: u8,
    pub content: &'a [u8],
    pub raw: &'a [u8],
}

impl<'a> Tlv<'a> {
    pub(crate) fn sequence(&self) -> Option<&'a [u8]> {
        if self.tag == 0x30 {
            Some(self.content)
        } else {
            None
        }
    }
}

pub(crate) fn read_tlv<'a>(input: &mut &'a [u8]) -> Option<Tlv<'a>> {
    if input.len() < 2 {
        return None;
    }
    let tag = input[0];
    let mut idx = 1;
    let first = input[idx];
    idx += 1;
    let len: usize = if first & 0x80 == 0 {
        first as usize
    } else {
        let num_bytes = (first & 0x7f) as usize;
        if num_bytes == 0 || num_bytes > 4 || input.len() < idx + num_bytes {
            return None;
        }
        let mut len: usize = 0;
        for &b in &input[idx..idx + num_bytes] {
            len = (len << 8) | b as usize;
        }
        idx += num_bytes;
        len
    };
    if input.len() < idx + len {
        return None;
    }
    let content = &input[idx..idx + len];
    let raw = &input[..idx + len];
    *input = &input[idx + len..];
    Some(Tlv { tag, content, raw })
}

fn time_to_unix(content: &[u8]) -> Option<i64> {
    let digits: Vec<u32> = content
        .iter()
        .copied()
        .take_while(|b| b.is_ascii_digit())
        .map(|b| (b - b'0') as u32)
        .collect();
    let (year, rest): (u32, &[u32]) = if digits.len() == 12 {
        (
            if digits[0] >= 5 {
                1900 + digits[0] * 10 + digits[1]
            } else {
                2000 + digits[0] * 10 + digits[1]
            },
            &digits[2..],
        )
    } else if digits.len() == 14 {
        (
            digits[0] * 1000 + digits[1] * 100 + digits[2] * 10 + digits[3],
            &digits[4..],
        )
    } else {
        return None;
    };
    let month = rest[0] * 10 + rest[1];
    let day = rest[2] * 10 + rest[3];
    let hour = rest[4] * 10 + rest[5];
    let minute = rest[6] * 10 + rest[7];
    let second = rest[8] * 10 + rest[9];
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year as i64, month, day);
    Some(days * 86_400 + hour as i64 * 3600 + minute as i64 * 60 + second as i64)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let m = month as i64;
    let y = if m <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(crate) fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) struct CertFields<'a> {
    pub issuer: &'a [u8],
    pub subject: &'a [u8],
    pub not_after: Option<i64>,
    pub extensions: &'a [u8],
}

pub(crate) fn parse_certificate_fields(cert: &[u8]) -> Option<CertFields<'_>> {
    let mut input = cert;
    let outer = read_tlv(&mut input)?;
    let mut tbs = outer.sequence()?;
    let tbs_tlv = read_tlv(&mut tbs)?;
    let mut tbs_content = tbs_tlv.sequence()?;

    if let Some(first) = read_tlv(&mut tbs_content) {
        if first.tag != 0xA0 {
            tbs_content = first.raw;
        }
    }
    let _serial = read_tlv(&mut tbs_content)?;
    let _signature = read_tlv(&mut tbs_content)?;
    let issuer = read_tlv(&mut tbs_content)?;
    if issuer.tag != 0x30 {
        return None;
    }
    let validity = read_tlv(&mut tbs_content)?;
    let mut validity_content = validity.sequence()?;
    let _not_before = read_tlv(&mut validity_content)?;
    let not_after_tlv = read_tlv(&mut validity_content)?;
    let not_after = if not_after_tlv.tag == 0x17 || not_after_tlv.tag == 0x18 {
        time_to_unix(not_after_tlv.content)
    } else {
        None
    };
    let subject = read_tlv(&mut tbs_content)?;
    if subject.tag != 0x30 {
        return None;
    }

    let mut extensions: &[u8] = &[];
    if let Some(_spki) = read_tlv(&mut tbs_content) {
        if let Some(ext_wrapper) = read_tlv(&mut tbs_content) {
            if ext_wrapper.tag == 0xA3 {
                let mut wrapper_input = ext_wrapper.content;
                if let Some(seq) = read_tlv(&mut wrapper_input) {
                    if seq.tag == 0x30 {
                        extensions = seq.content;
                    }
                }
            }
        }
    }

    Some(CertFields {
        issuer: issuer.raw,
        subject: subject.raw,
        not_after,
        extensions,
    })
}

const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1D, 0x13];

pub(crate) fn is_ca(cert: &[u8]) -> Option<bool> {
    let fields = parse_certificate_fields(cert)?;
    let mut exts = fields.extensions;
    while !exts.is_empty() {
        let ext = read_tlv(&mut exts)?;
        let mut ext_content = ext.sequence()?;
        let oid = read_tlv(&mut ext_content)?;
        if oid.tag != 0x06 {
            return None;
        }
        if oid.content != OID_BASIC_CONSTRAINTS {
            continue;
        }
        if let Some(critical) = read_tlv(&mut ext_content) {
            if critical.tag != 0x01 {
                ext_content = critical.raw;
            }
        }
        let value = read_tlv(&mut ext_content)?;
        if value.tag != 0x04 {
            return None;
        }
        let mut inner = value.content;
        let bc = read_tlv(&mut inner)?;
        if let Some(seq) = bc.sequence() {
            let mut bc_content = seq;
            if let Some(first) = read_tlv(&mut bc_content) {
                if first.tag == 0x01 {
                    return Some(!first.content.is_empty() && first.content[0] != 0);
                }
            }
            return Some(false);
        }
    }
    Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair};

    fn ca_params(cn: &str) -> CertificateParams {
        let mut params = CertificateParams::new(vec![format!("{cn}.example.invalid")]).unwrap();
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, cn);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
    }

    fn leaf_params(cn: &str) -> CertificateParams {
        let mut params = CertificateParams::new(vec![cn.to_string()]).unwrap();
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, cn);
        params.is_ca = IsCa::NoCa;
        params
    }

    #[test]
    fn self_signed_cert_issuer_equals_subject() {
        let key = KeyPair::generate().unwrap();
        let cert = ca_params("Self Anchor").self_signed(&key).unwrap();
        let fields = parse_certificate_fields(cert.der().as_ref()).unwrap();
        assert_eq!(fields.issuer, fields.subject);
        assert_eq!(is_ca(cert.der().as_ref()), Some(true));
    }

    #[test]
    fn leaf_cert_not_ca_and_issuer_differs() {
        let root_key = KeyPair::generate().unwrap();
        let root = ca_params("Test Root").self_signed(&root_key).unwrap();
        let leaf_key = KeyPair::generate().unwrap();
        let leaf = leaf_params("test.local")
            .signed_by(&leaf_key, &root, &root_key)
            .unwrap();
        let fields = parse_certificate_fields(leaf.der().as_ref()).unwrap();
        assert_ne!(fields.issuer, fields.subject);
        assert_eq!(is_ca(leaf.der().as_ref()), Some(false));
    }

    #[test]
    fn explicit_no_ca_sets_ca_false() {
        let mut params = leaf_params("test.local");
        params.is_ca = IsCa::ExplicitNoCa;
        let key = KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        assert_eq!(is_ca(cert.der().as_ref()), Some(false));
    }

    #[test]
    fn utctime_epoch_known_value() {
        let mut params = leaf_params("test.local");
        params.not_after = rcgen::date_time_ymd(2020, 1, 1);
        let key = KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        let fields = parse_certificate_fields(cert.der().as_ref()).unwrap();
        assert_eq!(fields.not_after, Some(1_577_836_800));
    }

    #[test]
    fn general_time_epoch_known_value() {
        let mut params = leaf_params("test.local");
        params.not_after = rcgen::date_time_ymd(2090, 6, 15);
        let key = KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        let fields = parse_certificate_fields(cert.der().as_ref()).unwrap();
        assert_eq!(fields.not_after, Some(3_801_168_000));
    }

    #[test]
    fn garbage_certificate_fails_parse() {
        assert!(parse_certificate_fields(&[0x30, 0x03, 0x01, 0x02, 0x03]).is_none());
        assert!(parse_certificate_fields(&[]).is_none());
        assert!(parse_certificate_fields(&[0x00, 0x00]).is_none());
    }

    #[test]
    fn truncated_length_fails_parse() {
        assert!(parse_certificate_fields(&[0x30, 0x10, 0x01]).is_none());
        assert!(parse_certificate_fields(&[0x30, 0xFF]).is_none());
    }
}
