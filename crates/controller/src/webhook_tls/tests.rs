use super::*;

use std::collections::BTreeMap;

use k8s_openapi::ByteString;
use k8s_openapi::api::core::v1::Secret;
use kube::core::ObjectMeta;
use rcgen::KeyPair;
use x509_parser::prelude::*;

/// Build a Secret shaped like one read back from the API (decoded `data` +
/// the notAfter annotation), for the `resolve_material` tests.
fn read_secret_from(ca: &Ca, leaf: &Leaf) -> Secret {
    let data = BTreeMap::from([
        (
            "tls.crt".to_string(),
            ByteString(leaf.cert_pem.clone().into_bytes()),
        ),
        (
            "tls.key".to_string(),
            ByteString(leaf.key_pem.clone().into_bytes()),
        ),
        (
            "ca.crt".to_string(),
            ByteString(ca.cert_pem.clone().into_bytes()),
        ),
        (
            "ca.key".to_string(),
            ByteString(ca.key_pem.clone().into_bytes()),
        ),
    ]);
    Secret {
        metadata: ObjectMeta {
            annotations: Some(BTreeMap::from([(
                WEBHOOK_CERT_NOT_AFTER_ANNOTATION.to_string(),
                leaf.not_after_unix.to_string(),
            )])),
            ..Default::default()
        },
        data: Some(data),
        ..Default::default()
    }
}

/// Collect the DNS-name SANs from a PEM-encoded certificate.
fn dns_sans(cert_pem: &str) -> Vec<String> {
    let pem = parse_x509_pem(cert_pem.as_bytes()).unwrap().1;
    let cert = pem.parse_x509().unwrap();
    let san = cert
        .subject_alternative_name()
        .unwrap()
        .expect("leaf must carry a SAN extension");
    san.value
        .general_names
        .iter()
        .filter_map(|n| match n {
            GeneralName::DNSName(d) => Some((*d).to_string()),
            _ => None,
        })
        .collect()
}

/// The issuer CommonName of a PEM-encoded certificate.
fn issuer_cn(cert_pem: &str) -> String {
    let pem = parse_x509_pem(cert_pem.as_bytes()).unwrap().1;
    let cert = pem.parse_x509().unwrap();
    cert.issuer()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .unwrap()
        .to_string()
}

#[test]
fn ca_is_a_ca_with_cert_sign() {
    let ca = mint_ca().unwrap();
    assert!(ca.cert_pem.contains("BEGIN CERTIFICATE"));
    assert!(ca.key_pem.contains("BEGIN PRIVATE KEY"));
    // Re-parse the CA as an issuer: proves it is a usable signing CA.
    let key = KeyPair::from_pem(&ca.key_pem).unwrap();
    rcgen::Issuer::from_ca_cert_pem(&ca.cert_pem, key)
        .expect("a minted CA must be loadable as an issuer");
    // The CA must assert the cA basic constraint.
    let pem = parse_x509_pem(ca.cert_pem.as_bytes()).unwrap().1;
    let cert = pem.parse_x509().unwrap();
    let bc = cert
        .basic_constraints()
        .unwrap()
        .expect("CA needs basicConstraints");
    assert!(bc.value.ca, "minted CA cert must have cA=true");
}

#[test]
fn leaf_carries_service_sans_and_chains_to_ca() {
    let ca = mint_ca().unwrap();
    let dns = service_dns_names("kopiur-webhook", "kopiur-system");
    let leaf = mint_leaf(&ca, &dns).unwrap();
    assert!(leaf.cert_pem.contains("BEGIN CERTIFICATE"));

    let sans = dns_sans(&leaf.cert_pem);
    assert!(
        sans.iter().any(|s| s == "kopiur-webhook.kopiur-system.svc"),
        "leaf SANs missing service DNS name: {sans:?}"
    );
    assert!(
        sans.iter()
            .any(|s| s == "kopiur-webhook.kopiur-system.svc.cluster.local"),
        "leaf SANs missing cluster-local DNS name: {sans:?}"
    );
    // The leaf must be issued by our CA (chains to the caBundle).
    assert_eq!(issuer_cn(&leaf.cert_pem), CA_COMMON_NAME);
}

#[test]
fn leaf_not_after_is_about_a_year_out() {
    let now = OffsetDateTime::now_utc();
    let ca = mint_ca_at(now).unwrap();
    let leaf = mint_leaf_at(&ca, &["svc.ns.svc".to_string()], now).unwrap();
    let expected = (now + Duration::days(LEAF_VALIDITY_DAYS)).unix_timestamp();
    assert_eq!(leaf.not_after_unix, expected);
}

#[test]
fn resolve_material_mints_when_secret_absent() {
    let dns = service_dns_names("kopiur-webhook", "ns");
    let m = resolve_material(None, &dns, 1_000_000_000).unwrap();
    assert!(m.write, "a fresh install must write the Secret");
    assert_eq!(issuer_cn(&m.leaf.cert_pem), CA_COMMON_NAME);
}

#[test]
fn resolve_material_reuses_a_fresh_cert() {
    let ca = mint_ca().unwrap();
    let dns = service_dns_names("kopiur-webhook", "ns");
    let leaf = mint_leaf(&ca, &dns).unwrap();
    let secret = read_secret_from(&ca, &leaf);
    // `now` well before expiry → no renewal, no write.
    let m = resolve_material(Some(&secret), &dns, leaf.not_after_unix - 365 * 86_400).unwrap();
    assert!(!m.write, "a fresh cert must not be rewritten");
    assert_eq!(m.ca.cert_pem, ca.cert_pem);
    assert_eq!(m.leaf.cert_pem, leaf.cert_pem);
}

#[test]
fn resolve_material_rotates_leaf_but_keeps_ca() {
    let ca = mint_ca().unwrap();
    let dns = service_dns_names("kopiur-webhook", "ns");
    let leaf = mint_leaf(&ca, &dns).unwrap();
    let secret = read_secret_from(&ca, &leaf);
    // `now` inside the renewal window → rotate the leaf, keep the CA so the
    // caBundle (and thus API-server trust) is undisturbed.
    let m = resolve_material(Some(&secret), &dns, leaf.not_after_unix - 10).unwrap();
    assert!(m.write, "an expiring leaf must be rotated");
    assert_eq!(
        m.ca.cert_pem, ca.cert_pem,
        "CA must be preserved across rotation"
    );
    assert_ne!(m.leaf.cert_pem, leaf.cert_pem, "a new leaf must be minted");
    assert_eq!(issuer_cn(&m.leaf.cert_pem), CA_COMMON_NAME);
}

#[test]
fn build_tls_secret_is_a_well_formed_tls_secret() {
    let ca = mint_ca().unwrap();
    let leaf = mint_leaf(&ca, &service_dns_names("kopiur-webhook", "ns")).unwrap();
    let s = build_tls_secret("kopiur-webhook-tls", "kopiur-system", &ca, &leaf);
    assert_eq!(s.type_.as_deref(), Some("kubernetes.io/tls"));
    assert_eq!(s.metadata.namespace.as_deref(), Some("kopiur-system"));
    let sd = s.string_data.expect("string_data");
    for k in ["tls.crt", "tls.key", "ca.crt", "ca.key"] {
        assert!(sd.contains_key(k), "TLS secret missing key {k}");
    }
    let ann = s.metadata.annotations.expect("annotations");
    assert_eq!(
        ann.get(WEBHOOK_CERT_NOT_AFTER_ANNOTATION)
            .map(String::as_str),
        Some(leaf.not_after_unix.to_string().as_str())
    );
    // Built via `child_labels`: the managed-by marker plus the webhook component.
    assert_eq!(
        s.metadata.labels.expect("labels"),
        std::collections::BTreeMap::from([
            (
                "app.kubernetes.io/managed-by".to_string(),
                "kopiur".to_string()
            ),
            (
                "app.kubernetes.io/component".to_string(),
                "webhook".to_string()
            ),
        ])
    );
}

#[test]
fn renewal_predicate_windows() {
    let now = 1_000_000_000;
    let day = 86_400;
    // Fresh leaf (~1 year out): no renewal.
    assert!(!needs_renewal(now + 365 * day, now));
    // Just outside the window: still no renewal.
    assert!(!needs_renewal(
        now + (LEAF_RENEW_BEFORE_DAYS + 1) * day,
        now
    ));
    // Inside the window: renew.
    assert!(needs_renewal(now + (LEAF_RENEW_BEFORE_DAYS - 1) * day, now));
    // Already expired: renew.
    assert!(needs_renewal(now - day, now));
}
