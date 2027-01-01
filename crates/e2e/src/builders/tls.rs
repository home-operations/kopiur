//! Certificates for the HTTPS fixtures: a private CA and a leaf it signs.

use anyhow::{Context, Result};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use sha2::{Digest, Sha256};

/// Throwaway TLS material for one fixture, all PEM.
#[derive(Debug, Clone)]
pub struct ServingCerts {
    /// The CA certificate, for a client's CA bundle.
    pub ca_pem: String,
    /// The leaf certificate the server presents.
    pub cert_pem: String,
    /// The leaf's private key.
    pub key_pem: String,
}

/// Mint [`ServingCerts`] for `dns_names`, signed by a new CA called `ca_name`.
/// Mirrors `crates/controller/src/webhook_tls.rs`. rcgen's default validity window
/// (1975–4096) is fine for a throwaway certificate.
pub fn mint_serving_certs(
    ca_name: &str,
    dns_names: Vec<String>,
) -> Result<ServingCerts, rcgen::Error> {
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
        KeyPair, KeyUsagePurpose,
    };

    let ca_key = KeyPair::generate()?;
    let mut ca_params = CertificateParams::new(Vec::<String>::new())?;
    ca_params
        .distinguished_name
        .push(DnType::CommonName, ca_name);
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let ca_cert = ca_params.self_signed(&ca_key)?;
    let ca_pem = ca_cert.pem();

    let issuer = Issuer::from_ca_cert_pem(&ca_pem, ca_key)?;
    let leaf_key = KeyPair::generate()?;
    // `new` populates `subject_alt_names` with a DnsName SAN per entry.
    let mut leaf_params = CertificateParams::new(dns_names)?;
    leaf_params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf_cert = leaf_params.signed_by(&leaf_key, &issuer)?;

    Ok(ServingCerts {
        ca_pem,
        cert_pem: leaf_cert.pem(),
        key_pem: leaf_key.serialize_pem(),
    })
}

/// SHA-256 of the first certificate in `cert_pem`, as 64 lower-case hex digits: what
/// kopia compares with `--server-cert-fingerprint`. The hash covers the DER bytes, not
/// the PEM text.
pub fn cert_fingerprint(cert_pem: &[u8]) -> Result<String> {
    let der = CertificateDer::from_pem_slice(cert_pem)
        .map_err(|e| anyhow::anyhow!("{e}"))
        .context("no certificate in the PEM")?;
    Ok(Sha256::digest(&der)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

#[cfg(test)]
mod tests;
