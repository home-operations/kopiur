use super::*;

fn mint() -> ServingCerts {
    mint_serving_certs("test-ca", vec!["server.example".into()]).expect("mint")
}

#[test]
fn leaf_is_not_the_ca() {
    let certs = mint();
    assert_ne!(certs.cert_pem, certs.ca_pem);
    assert_ne!(
        cert_fingerprint(certs.cert_pem.as_bytes()).unwrap(),
        cert_fingerprint(certs.ca_pem.as_bytes()).unwrap()
    );
}

/// Expected value from `openssl x509 -noout -fingerprint -sha256`.
#[test]
fn fingerprint_matches_openssl() {
    const CERT: &str = "-----BEGIN CERTIFICATE-----
MIIBezCCASGgAwIBAgIUVvYdO6eVoq1mZXWRstRWKijLvg8wCgYIKoZIzj0EAwIw
EjEQMA4GA1UEAwwHZXhhbXBsZTAgFw0yNjEyMzEyMDExMjFaGA8yMTI2MTIwNzIw
MTEyMVowEjEQMA4GA1UEAwwHZXhhbXBsZTBZMBMGByqGSM49AgEGCCqGSM49AwEH
A0IABLiofX+/UGJUZRrDxoQPJ9KG7v4flzwsZZTrsvqHjgqE6Gf8cOKGq+J9wIYX
hPmXnbKrDUfZJeefN+EH82FQfTujUzBRMB0GA1UdDgQWBBRP12CUuo2YmOhjIbas
Sla35INc1zAfBgNVHSMEGDAWgBRP12CUuo2YmOhjIbasSla35INc1zAPBgNVHRMB
Af8EBTADAQH/MAoGCCqGSM49BAMCA0gAMEUCIDnsq+DuvGzoz/CCTY+isqTmMxSk
njzVM1XjpNBDDI4EAiEA7m11Ez74Awif9sBUFPVApHpAwn/VqbvqnYjVqb0hsIU=
-----END CERTIFICATE-----
";
    assert_eq!(
        cert_fingerprint(CERT.as_bytes()).unwrap(),
        "60fb9f2cbc623155876e5aec39e1b003492d01aa3dbce589ad5f31dbd04ae432"
    );
}

/// kopia accepts only the leaf's fingerprint, and a chain puts the leaf first.
#[test]
fn fingerprint_of_a_chain_is_the_leafs() {
    let certs = mint();
    let chain = format!("{}{}", certs.cert_pem, certs.ca_pem);
    assert_eq!(
        cert_fingerprint(chain.as_bytes()).unwrap(),
        cert_fingerprint(certs.cert_pem.as_bytes()).unwrap()
    );
}

#[test]
fn fingerprint_of_something_else_is_an_error() {
    assert!(cert_fingerprint(b"").is_err());
    assert!(cert_fingerprint(mint().key_pem.as_bytes()).is_err());
}
