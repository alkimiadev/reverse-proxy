---
id: tls/pemfile-migration
name: Migrate rustls-pemfile → rustls-pki-types parsing in src/tls/config.rs
status: pending
depends_on: [ops/dep-security-bumps]
scope: narrow
risk: low
impact: component
level: implementation
---

## Description

`rustls-pemfile` is unmaintained (RUSTSEC-2025-0134, RUSTSEC advisory, no
fixed version — see [review #012 W3](../../../docs/reviews/012-dependency-staleness-and-rustsec-audit.md)).
Upstream's recommendation is `rustls-pki-types` parsing APIs, which we
already depend on.

Usage is confined to manual-cert loading in `src/tls/config.rs`
(`load_certs` parsing `cert_path`, and the `key_path` PEM parser). Replace
the `rustls_pemfile::certs()` / `private_key()` calls with the equivalent
`rustls_pki_types::pem::PemObject` APIs (`CertificateDer::pem_file_iter()`,
`PrivateKeyDer::from_pem_file()`), preserving current semantics: all PEM
certificate blocks are collected in file order, malformed blocks are
skipped/errored exactly as before. Then remove `rustls-pemfile` from
`Cargo.toml` and `Cargo.lock`.

Land this **before** any TLS-hygiene work (review #013 W1 fix touches the
same file — see `tls/chain-hygiene`).

## Acceptance Criteria

- [ ] `src/tls/config.rs` no longer references `rustls_pemfile`
- [ ] `rustls-pemfile` removed from `Cargo.toml` and absent from `Cargo.lock`
- [ ] `rustls-pki-types` pin bumped within its line as needed (0.23.49-era compatible, e.g. ≥1.16.0)
- [ ] Manual TLS mode still loads certs/keys from PEM paths in all existing tests (`rcgen`-generated fixtures)
- [ ] Error behavior on malformed/missing PEM files preserved (same error messages class, no silent success)
- [ ] `cargo test`, `cargo clippy`, `cargo build --release` pass

## References

- docs/reviews/012-dependency-staleness-and-rustsec-audit.md — W3
- docs/reviews/013-tls-health-certh-findings.md — W1 (touching the same file next)
- tasks/tls/manual-tls.md — the original pemfile-based loader

## Notes

> To be filled by implementation agent

## Summary

> To be filled on completion
