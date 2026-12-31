use super::*;
use crate::error::KopiaServerError;
use crate::testutil::from_yaml;
use kube::core::CustomResourceExt;

const HEX: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";

/// Embeds the block in a CRD so kube's structural-schema rewriter runs over it.
#[derive(kube::CustomResource, Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[kube(group = "test.kopiur", version = "v1", kind = "Probe")]
struct ProbeSpec {
    backend: KopiaServerBackend,
}

#[test]
fn the_block_has_a_structural_schema() {
    let crd = serde_json::to_value(Probe::crd()).unwrap();
    let backend = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["backend"];
    let trust = &backend["properties"]["trust"];
    for key in ["fingerprint", "caBundle", "systemRoots"] {
        assert!(trust["properties"].get(key).is_some(), "{key}: {trust}");
    }
    assert_eq!(trust["default"], serde_json::json!({ "systemRoots": {} }));
    let mode = &backend["properties"]["snapshotIdentity"];
    assert_eq!(mode["default"], "PerPolicy");
    assert_eq!(mode["enum"], serde_json::json!(["PerPolicy", "Login"]));
    assert_eq!(backend["required"], serde_json::json!(["login", "url"]));
}

#[test]
fn the_block_round_trips_with_every_field() {
    let b: KopiaServerBackend = from_yaml(&format!(
        r#"
url: https://kopia.example.com:51515
trust: {{ fingerprint: {{ sha256: "{HEX}" }} }}
login:
  username: kopiur
  hostname: cluster-a
  passwordSecretRef: {{ name: kopia-login, key: password }}
snapshotIdentity: Login
"#
    ));
    assert_eq!(
        b.trust,
        ServerTrust::Fingerprint(FingerprintTrust { sha256: HEX.into() })
    );
    assert_eq!(b.login.username, "kopiur");
    assert_eq!(b.login.password_secret_ref.key.as_deref(), Some("password"));
    assert_eq!(b.snapshot_identity, SnapshotIdentityMode::Login);
    let back: KopiaServerBackend =
        serde_json::from_value(serde_json::to_value(&b).unwrap()).unwrap();
    assert_eq!(b, back);
}

#[test]
fn trust_and_identity_mode_default_when_absent() {
    let b: KopiaServerBackend = from_yaml(
        "{ url: \"https://k:1\", login: { username: u, hostname: h, passwordSecretRef: { name: s } } }",
    );
    assert_eq!(b.trust, ServerTrust::SystemRoots(SystemRootsTrust {}));
    assert_eq!(b.snapshot_identity, SnapshotIdentityMode::PerPolicy);
}

#[test]
fn urls_normalise_to_scheme_host_and_port() {
    for (raw, want) in [
        ("https://kopia:51515", "https://kopia:51515"),
        ("https://kopia:51515/", "https://kopia:51515"),
        (
            "https://KOPIA.Example.com:51515",
            "https://kopia.example.com:51515",
        ),
        // kopia dials host:port and has no default, so 443 is spelled out.
        ("https://kopia", "https://kopia:443"),
        ("https://kopia:443", "https://kopia:443"),
        ("https://[::1]:51515", "https://[::1]:51515"),
    ] {
        let url = ServerUrl::parse(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
        assert_eq!(url.as_str(), want, "{raw}");
        assert_eq!(url.to_string(), want);
        assert_eq!(ServerUrl::parse(url.as_str()), Ok(url), "{raw}");
    }
}

#[test]
fn bad_urls_are_rejected_for_the_right_reason() {
    let kind = |raw: &str| ServerUrl::parse(raw).expect_err(raw);
    for raw in [
        "",
        "kopia",
        "https://",
        "https://kopia:99999",
        "https://kopia:0",
    ] {
        assert!(
            matches!(kind(raw), KopiaServerError::UrlUnparseable { .. }),
            "{raw}"
        );
    }
    for raw in ["http://kopia:51515", "kopia:51515", "unix+https:///run/k"] {
        assert!(
            matches!(kind(raw), KopiaServerError::UrlNotHttps { .. }),
            "{raw}"
        );
    }
    for (raw, part) in [
        ("https://user@kopia:1", "a username or password"),
        ("https://:pw@kopia:1", "a username or password"),
        ("https://kopia:1/repo", "a path"),
        ("https://kopia:1/?", "a query"),
        ("https://kopia:1/?a=b", "a query"),
        ("https://kopia:1/#x", "a fragment"),
    ] {
        assert_eq!(kind(raw), KopiaServerError::UrlExtraPart { part }, "{raw}");
    }
}

/// A URL can carry a password by mistake, and errors reach events and logs.
#[test]
fn url_errors_never_echo_the_url() {
    for raw in [
        "https://u:hunter2@kopia:1",
        "http://u:hunter2@kopia:1",
        "https://u:hunter2@kopia:99999",
        "https://kopia:1/?token=hunter2",
        "u:hunter2@kopia:1",
    ] {
        let err = ServerUrl::parse(raw).unwrap_err();
        assert!(!err.to_string().contains("hunter2"), "{err}");
        assert!(!format!("{err:?}").contains("hunter2"), "{err:?}");
    }
}

#[test]
fn fingerprints_drop_colons_and_case() {
    let colons = HEX
        .to_uppercase()
        .as_bytes()
        .chunks(2)
        .map(|c| std::str::from_utf8(c).unwrap().to_string())
        .collect::<Vec<_>>()
        .join(":");
    for raw in [HEX.to_string(), HEX.to_uppercase(), colons] {
        assert_eq!(CertFingerprint::parse(&raw).unwrap().as_str(), HEX);
    }
    for raw in [
        "",
        ":",
        &HEX[1..],
        &format!("{HEX}0"),
        &HEX.replace('a', "g"),
    ] {
        assert!(
            matches!(
                CertFingerprint::parse(raw),
                Err(KopiaServerError::InvalidFingerprint { .. })
            ),
            "{raw}"
        );
    }
}

#[test]
fn logins_accept_only_the_documented_characters() {
    let login = ServerLogin::new("kopiur", "cluster-a.b_1").unwrap();
    assert_eq!(login.username(), "kopiur");
    assert_eq!(login.hostname(), "cluster-a.b_1");
    assert_eq!(login.to_string(), "kopiur@cluster-a.b_1");
    for bad in ["", "Kopiur", "a@b", "a/b", "a b", "a:b", "\u{e9}"] {
        for (user, host, field) in [(bad, "h", "username"), ("u", bad, "hostname")] {
            match ServerLogin::new(user, host) {
                Err(KopiaServerError::InvalidLogin { field: f, value }) => {
                    assert_eq!((f, value.as_str()), (field, bad));
                }
                other => panic!("{bad:?} as {field}: {other:?}"),
            }
        }
    }
}

#[test]
fn trust_parses_into_an_anchor() {
    let parse = |yaml: &str| TrustAnchor::parse(&from_yaml::<ServerTrust>(yaml));
    assert_eq!(parse("systemRoots: {}"), Ok(TrustAnchor::SystemRoots));
    assert_eq!(
        parse(&format!("fingerprint: {{ sha256: \"{HEX}\" }}")),
        Ok(TrustAnchor::Fingerprint(
            CertFingerprint::parse(HEX).unwrap()
        ))
    );
    assert_eq!(
        parse("caBundle: { name: ca }"),
        Ok(TrustAnchor::CaBundle {
            config_map: "ca".into(),
            key: "ca.crt".into()
        })
    );
    for (yaml, field) in [
        ("caBundle: { name: \"\" }", "name"),
        ("caBundle: { name: ca, key: \" \" }", "key"),
    ] {
        assert_eq!(parse(yaml), Err(KopiaServerError::BlankCaBundle { field }));
    }
}

#[test]
fn every_message_is_well_formed_and_names_its_field() {
    let errs = [
        ServerUrl::parse("").unwrap_err(),
        ServerUrl::parse("http://k").unwrap_err(),
        ServerUrl::parse("https://k/p").unwrap_err(),
        CertFingerprint::parse("x").unwrap_err(),
        ServerLogin::new("A", "h").unwrap_err(),
        KopiaServerError::BlankCaBundle { field: "name" },
        KopiaServerError::BlankPasswordSecret { field: "name" },
    ];
    for e in errs {
        let msg = e.to_string();
        assert_eq!(crate::message_shape_issue(&msg), None, "{msg}");
        assert!(msg.contains("spec.backend.kopiaServer."), "{msg}");
        assert!(msg.contains("Fix: "), "{msg}");
    }
}

#[test]
fn a_repository_backend_selects_a_server_and_owns_no_storage() {
    use crate::backend::{Backend, BackendRef};
    let backend: Backend = from_yaml(
        "kopiaServer: { url: \"https://kopia:51515\", trust: { caBundle: { name: ca } }, login: \
         { username: kopiur, hostname: cluster-a, passwordSecretRef: { name: login } } }",
    );
    let Backend::KopiaServer(server) = &backend else {
        panic!("{backend:?}")
    };
    assert_eq!(backend.kind_str(), "KopiaServer");
    assert_eq!(backend.kopia_server(), Some(server));
    assert_eq!(backend.split(), BackendRef::Server(server));
    // Nothing that belongs to storage kopia opens itself.
    assert_eq!(backend.filesystem(), None);
    assert!(!backend.connects_in_process());
    assert_eq!(backend.auth_secret_ref(), None);
    assert_eq!(backend.workload_identity(), None);
    assert_eq!(backend.tls_ca_bundle_ref(), None);

    // Its CA bundle is its own.
    let ca = backend.ca_bundle().expect("a CA bundle");
    assert_eq!((ca.config_map, ca.key), (Some("ca"), "ca.crt"));
    assert_eq!(ca.field, "spec.backend.kopiaServer.trust.caBundle");
    for trust in ["systemRoots: {}", "fingerprint: { sha256: ab }"] {
        let other: Backend = from_yaml(&format!(
            "kopiaServer: {{ url: \"https://kopia\", trust: {{ {trust} }}, login: {{ username: u, \
             hostname: h, passwordSecretRef: {{ name: l }} }} }}"
        ));
        assert_eq!(other.ca_bundle(), None, "{trust}");
    }
    let s3: Backend =
        from_yaml("s3: { bucket: b, tls: { caBundleRef: { configMapName: s3-ca, key: k } } }");
    let ca = s3.ca_bundle().expect("a CA bundle");
    assert_eq!((ca.config_map, ca.key), (Some("s3-ca"), "k"));
    assert_eq!(ca.field, "tls.caBundleRef");

    let s3: Backend = from_yaml("s3: { bucket: b }");
    assert_eq!(s3.kopia_server(), None);
}
