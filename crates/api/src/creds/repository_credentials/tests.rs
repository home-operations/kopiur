use super::*;
use crate::testutil::from_yaml;

fn names(c: &RepositoryCredentials<'_>, ns: Option<&str>) -> Vec<(String, Option<String>)> {
    c.secret_refs(ns)
        .into_iter()
        .map(|r| (r.name, r.namespace))
        .collect()
}

#[test]
fn direct_secrets_are_password_first_and_deduplicated() {
    let password: SecretKeyRef = from_yaml("{ name: pw }");
    let keys: SecretRef = from_yaml("{ name: keys, namespace: other }");
    let same: SecretRef = from_yaml("{ name: pw }");
    let with = |storage| RepositoryCredentials::EncryptionPassword {
        password: &password,
        storage,
    };
    let pw = ("pw".to_string(), Some("ns".to_string()));
    assert_eq!(names(&with(None), Some("ns")), vec![pw.clone()]);
    assert_eq!(names(&with(Some(&same)), Some("ns")), vec![pw.clone()]);
    assert_eq!(
        names(&with(Some(&keys)), Some("ns")),
        [pw, ("keys".to_string(), Some("other".to_string()))]
    );
}

#[test]
fn a_server_user_needs_one_secret() {
    let password: SecretKeyRef = from_yaml("{ name: login, key: password }");
    let login = ServerLogin::new("u", "h").unwrap();
    let creds = RepositoryCredentials::ServerUser {
        login: &login,
        password: &password,
    };
    assert_eq!(names(&creds, None), [("login".to_string(), None)]);
}

#[test]
fn each_password_knows_its_field_and_key() {
    let keyless: SecretKeyRef = from_yaml("{ name: pw }");
    let keyed: SecretKeyRef = from_yaml("{ name: login, key: pass }");
    let login = ServerLogin::new("u", "h").unwrap();
    let direct = RepositoryCredentials::EncryptionPassword {
        password: &keyless,
        storage: None,
    };
    let server = RepositoryCredentials::ServerUser {
        login: &login,
        password: &keyed,
    };
    assert_eq!(direct.password(), &keyless);
    assert_eq!(direct.password_key(), "KOPIA_PASSWORD");
    assert_eq!(direct.password_field(), "spec.encryption.passwordSecretRef");
    assert_eq!(server.password(), &keyed);
    assert_eq!(server.password_key(), "pass");
    assert_eq!(
        server.password_field(),
        "spec.backend.kopiaServer.login.passwordSecretRef"
    );
}
