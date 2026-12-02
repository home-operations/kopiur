//! Credential Secrets reaching the mover env: envFrom, prefixes, and the
//! custom password key (#725).

use super::*;

#[test]
fn job_mounts_each_distinct_creds_secret_and_result_configmap_env() {
    // Object-store bootstrap: password secret + backend auth secret both reach
    // the mover (one envFrom each), and the result ConfigMap name is exported.
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.creds_secrets = vec![
        CredsEnvFrom::plain("kopia-password"),
        CredsEnvFrom::plain("s3-creds"),
    ];
    i.result_configmap = Some("repo-discovery");

    let job = build_job(&i).unwrap();
    let container = &job.spec.unwrap().template.spec.unwrap().containers[0];

    let env_from = container.env_from.as_ref().expect("envFrom present");
    let names: Vec<&str> = env_from
        .iter()
        .filter_map(|e| e.secret_ref.as_ref().map(|s| s.name.as_str()))
        .collect();
    assert_eq!(names, vec!["kopia-password", "s3-creds"]);

    let env = container.env.as_ref().unwrap();
    let result_env = env
        .iter()
        .find(|e| e.name == RESULT_CONFIGMAP_ENV)
        .expect("result configmap env present");
    assert_eq!(result_env.value.as_deref(), Some("repo-discovery"));
}

/// #725: a password under a custom Secret key must reach kopia as
/// `KOPIA_PASSWORD`. `envFrom` alone exposes it under its own name only.
#[test]
fn custom_password_key_is_mapped_onto_kopia_password() {
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.creds_secrets = vec![
        CredsEnvFrom::plain("kopiur").with_password_key(Some("KOPIUR_PASSWORD")),
        CredsEnvFrom::plain("s3-creds"),
    ];

    let job = build_job(&i).unwrap();
    let container = &job.spec.unwrap().template.spec.unwrap().containers[0];
    let password: Vec<_> = container
        .env
        .as_ref()
        .unwrap()
        .iter()
        .filter(|e| e.name == "KOPIA_PASSWORD")
        .collect();
    assert_eq!(password.len(), 1, "exactly one KOPIA_PASSWORD env var");
    assert!(
        password[0].value.is_none(),
        "plaintext must never ride the Job spec"
    );
    let sel = password[0]
        .value_from
        .as_ref()
        .and_then(|v| v.secret_key_ref.as_ref())
        .expect("secretKeyRef");
    assert_eq!(sel.name, "kopiur");
    assert_eq!(sel.key, "KOPIUR_PASSWORD");
    assert_eq!(sel.optional, Some(false));
    // The Secret's other keys still load through envFrom.
    assert_eq!(container.env_from.as_ref().unwrap().len(), 2);
}

#[test]
fn default_password_key_adds_no_explicit_env() {
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.creds_secrets = vec![CredsEnvFrom::plain("kopiur").with_password_key(None)];

    let job = build_job(&i).unwrap();
    let container = &job.spec.unwrap().template.spec.unwrap().containers[0];
    assert!(
        container
            .env
            .as_ref()
            .unwrap()
            .iter()
            .all(|e| e.name != "KOPIA_PASSWORD"),
        "envFrom already delivers KOPIA_PASSWORD"
    );
}

#[test]
fn password_env_keeps_the_envfrom_prefix() {
    let env = CredsEnvFrom::prefixed("dst", "KOPIUR_DEST_")
        .with_password_key(Some("pw"))
        .password_env()
        .unwrap();
    assert_eq!(env.name, "KOPIUR_DEST_KOPIA_PASSWORD");
}

#[test]
fn prefixed_creds_secret_becomes_a_prefixed_envfrom() {
    // The replication destination Secret rides under KOPIUR_DEST_ so its keys
    // (AWS_*, …) do not collide with the source's identically named ones (#200).
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.creds_secrets = vec![
        CredsEnvFrom::plain("source-creds"),
        CredsEnvFrom::prefixed("dest-creds", "KOPIUR_DEST_"),
    ];

    let job = build_job(&i).unwrap();
    let container = &job.spec.unwrap().template.spec.unwrap().containers[0];
    let env_from = container.env_from.as_ref().expect("envFrom present");

    // Source Secret is verbatim; destination Secret carries the prefix.
    let source = env_from
        .iter()
        .find(|e| e.secret_ref.as_ref().map(|s| s.name.as_str()) == Some("source-creds"))
        .expect("source envFrom");
    assert_eq!(source.prefix, None);
    let dest = env_from
        .iter()
        .find(|e| e.secret_ref.as_ref().map(|s| s.name.as_str()) == Some("dest-creds"))
        .expect("dest envFrom");
    assert_eq!(dest.prefix.as_deref(), Some("KOPIUR_DEST_"));
}

#[test]
fn secret_key_env_shape() {
    let env = secret_key_env("KOPIUR_DEST_KOPIA_PASSWORD", "dst-pw", "pw");
    assert_eq!(env.name, "KOPIUR_DEST_KOPIA_PASSWORD");
    assert_eq!(env.value, None, "the plaintext never rides the pod spec");
    let source = env.value_from.expect("valueFrom");
    let sel = source.secret_key_ref.expect("secretKeyRef");
    assert_eq!(sel.name, "dst-pw");
    assert_eq!(sel.key, "pw");
    assert_eq!(
        sel.optional,
        Some(false),
        "a missing Secret/key fails loudly"
    );
    assert!(source.config_map_key_ref.is_none() && source.field_ref.is_none());
}
