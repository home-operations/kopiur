use super::*;

fn enc_with_key(key: Option<&str>) -> kopiur_api::common::Encryption {
    serde_json::from_value(serde_json::json!({
        "passwordSecretRef": { "name": "kopiur", "key": key }
    }))
    .unwrap()
}

/// #725: `passwordSecretRef.key` was ignored — every pod loaded the Secret
/// through `envFrom` alone, so only a key literally named `KOPIA_PASSWORD`
/// reached kopia. The password Secret (always first) now carries the key.
#[test]
fn repo_creds_carries_a_custom_password_key_on_the_password_secret() {
    let out = storage_creds(
        vec!["kopiur".into(), "s3-keys".into()],
        &enc_with_key(Some("KOPIUR_PASSWORD")),
    );
    assert_eq!(
        out,
        vec![
            crate::jobs::CredsEnvFrom::plain("kopiur").with_password_key(Some("KOPIUR_PASSWORD")),
            crate::jobs::CredsEnvFrom::plain("s3-keys"),
        ]
    );
    let env = crate::jobs::creds_password_env(&out);
    assert_eq!(env.len(), 1);
    assert_eq!(env[0].name, "KOPIA_PASSWORD");
    let sel = env[0]
        .value_from
        .as_ref()
        .and_then(|v| v.secret_key_ref.as_ref())
        .expect("secretKeyRef");
    assert_eq!(
        (sel.name.as_str(), sel.key.as_str()),
        ("kopiur", "KOPIUR_PASSWORD")
    );
}

/// A projected copy is renamed but keeps its keys, so the key follows the
/// resolved name, not the spec's.
#[test]
fn repo_creds_keys_the_projected_copy_name() {
    let out = storage_creds(vec!["app-snap-creds-0".into()], &enc_with_key(Some("pw")));
    let env = crate::jobs::creds_password_env(&out);
    let sel = env[0]
        .value_from
        .as_ref()
        .unwrap()
        .secret_key_ref
        .as_ref()
        .unwrap();
    assert_eq!(sel.name, "app-snap-creds-0");
    assert_eq!(sel.key, "pw");
}

#[test]
fn repo_creds_with_the_default_key_stays_envfrom_only() {
    for key in [None, Some("KOPIA_PASSWORD")] {
        let out = storage_creds(vec!["kopiur".into()], &enc_with_key(key));
        assert_eq!(out, vec![crate::jobs::CredsEnvFrom::plain("kopiur")]);
        assert!(crate::jobs::creds_password_env(&out).is_empty());
    }
}

/// A kopia server login's password is not the repository's, but it reaches kopia under
/// the same name.
#[test]
fn a_server_logins_password_is_mapped_the_same_way() {
    use kopiur_api::repository::RepositoryRoute;
    let route = |key: serde_json::Value| {
        let backend: kopiur_api::backend::Backend = serde_json::from_value(serde_json::json!({
            "kopiaServer": { "url": "https://kopia", "login": { "username": "u", "hostname": "h",
                "passwordSecretRef": { "name": "login", "key": key } } } }))
        .unwrap();
        RepositoryRoute::resolve(backend.split(), None).unwrap()
    };
    let custom = route(serde_json::json!("password"));
    let out = repo_creds(vec!["login".into()], &custom.credentials());
    let env = crate::jobs::creds_password_env(&out);
    assert_eq!(env[0].name, "KOPIA_PASSWORD");
    let sel = env[0]
        .value_from
        .as_ref()
        .and_then(|v| v.secret_key_ref.as_ref())
        .unwrap();
    assert_eq!((sel.name.as_str(), sel.key.as_str()), ("login", "password"));

    let default = route(serde_json::Value::Null);
    let out = repo_creds(vec!["login".into()], &default.credentials());
    assert_eq!(out, vec![crate::jobs::CredsEnvFrom::plain("login")]);
}
