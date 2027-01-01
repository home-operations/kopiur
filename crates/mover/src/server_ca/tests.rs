use super::*;
use crate::workspec::RepositoryConnect;

const PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n";

fn server(trust: serde_json::Value) -> ServerConnectSpec {
    let wire = serde_json::json!({ "kopiaServer": {
        "url": "https://kopia:51515",
        "trust": trust,
        "login": { "username": "u", "hostname": "h" },
        "snapshotIdentity": "PerPolicy",
        "mode": "ReadWrite",
    } });
    match serde_json::from_value(wire).unwrap() {
        RepositoryConnect::Server(server) => *server,
        RepositoryConnect::Direct(direct) => panic!("{direct:?}"),
    }
}

fn bundle(file: &std::path::Path, pem: &str) -> ServerConnectSpec {
    server(serde_json::json!({ "caBundle": { "file": file, "pem": pem } }))
}

fn env(value: &std::path::Path) -> impl Fn(&str) -> Option<String> {
    let value = value.display().to_string();
    move |key| (key == "SSL_CERT_FILE").then(|| value.clone())
}

#[test]
fn the_bundle_is_written_where_kopia_looks() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("kopia/ca.pem");
    stage_ca_bundle(&bundle(&file, PEM), env(&file)).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), PEM);
    // A retried container finds the file already there.
    stage_ca_bundle(&bundle(&file, PEM), env(&file)).unwrap();
}

/// kopia itself reports none of these: it would only call the certificate untrusted.
#[test]
fn a_bundle_kopia_would_not_find_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("ca.pem");
    let elsewhere = dir.path().join("system.pem");

    let unset = stage_ca_bundle(&bundle(&file, PEM), |_| None).unwrap_err();
    assert!(unset.to_string().contains("but it is unset"), "{unset}");
    let other = stage_ca_bundle(&bundle(&file, PEM), env(&elsewhere)).unwrap_err();
    assert!(other.to_string().contains("system.pem"), "{other}");
    assert!(!file.exists() && !elsewhere.exists(), "nothing is written");

    for pem in ["", "not a certificate"] {
        let empty = stage_ca_bundle(&bundle(&file, pem), env(&file)).unwrap_err();
        assert!(
            matches!(empty, ServerRunError::CaBundleInvalid(_)),
            "{empty}"
        );
    }

    std::fs::write(&elsewhere, "a file").unwrap();
    let below_a_file = elsewhere.join("ca.pem");
    let unwritable = stage_ca_bundle(&bundle(&below_a_file, PEM), env(&below_a_file)).unwrap_err();
    assert!(
        matches!(unwritable, ServerRunError::CaFileWrite { .. }),
        "{unwritable}"
    );
}

#[test]
fn other_trust_needs_nothing() {
    for trust in [
        serde_json::json!({ "systemRoots": {} }),
        serde_json::json!({ "fingerprint": { "sha256": "ab".repeat(32) } }),
    ] {
        stage_ca_bundle(&server(trust), |_| None).unwrap();
    }
}

/// The bundle is copied into the Job, where whoever may read Jobs can read it.
#[test]
fn a_bundle_with_anything_but_certificates_is_refused_without_repeating_it() {
    let block = |label: &str| format!("-----BEGIN {label}-----\nc2VjcmV0\n-----END {label}-----\n");
    for (extra, named) in [
        (block("PRIVATE KEY"), "a PRIVATE KEY block"),
        (block("RSA PRIVATE KEY"), "a RSA PRIVATE KEY block"),
        (
            block("ENCRYPTED PRIVATE KEY"),
            "a ENCRYPTED PRIVATE KEY block",
        ),
        (block("TRUSTED CERTIFICATE"), "a TRUSTED CERTIFICATE block"),
        // Not PEM any more, and still a key.
        (
            "---- BEGIN SSH2 PRIVATE KEY ----\nc2VjcmV0\n".to_string(),
            "a private key",
        ),
        (
            block("hunter2 hunter2"),
            "a block that is not a certificate",
        ),
    ] {
        for pem in [format!("{PEM}{extra}"), format!("{extra}{PEM}")] {
            let err = check_ca_pem(&pem).expect_err(&extra);
            let message = err.to_string();
            assert!(message.contains(named), "{message}");
            assert!(
                !message.contains("c2VjcmV0") && !message.contains("hunter2"),
                "{message}"
            );
            assert_eq!(kopiur_api::message_shape_issue(&message), None, "{message}");
        }
    }
    assert_eq!(
        check_ca_pem(&format!("Root CA 1\n=========\n{PEM}\n# next\n{PEM}")),
        Ok(())
    );
}
