//! The container env: the serialized work spec survives kubelet expansion,
//! extra env ordering, and the CA bundle riding the work spec.

use super::*;

/// The kubelet's env-value expansion, ported from Kubernetes
/// `third_party/forked/golang/expansion/expand.go`: `$(NAME)` is replaced
/// when `NAME` is defined, `$$` becomes `$`, anything else is literal.
fn kubelet_expand(input: &str, vars: &BTreeMap<&str, &str>) -> String {
    let bytes = input.as_bytes();
    let mut out = String::new();
    let mut checkpoint = 0;
    let mut cursor = 0;
    while cursor < bytes.len() {
        if bytes[cursor] == b'$' && cursor + 1 < bytes.len() {
            out.push_str(&input[checkpoint..cursor]);
            let rest = &input[cursor + 1..];
            let first = rest.chars().next().unwrap();
            let advance = match first {
                '$' => {
                    out.push('$');
                    1
                }
                '(' => match rest.find(')') {
                    Some(close) => {
                        let name = &rest[1..close];
                        match vars.get(name) {
                            Some(value) => out.push_str(value),
                            None => out.push_str(&format!("$({name})")),
                        }
                        close + 1
                    }
                    None => {
                        out.push_str("$(");
                        1
                    }
                },
                other => {
                    out.push('$');
                    out.push(other);
                    other.len_utf8()
                }
            };
            cursor += advance;
            checkpoint = cursor + 1;
        }
        cursor += 1;
    }
    out.push_str(&input[checkpoint.min(input.len())..]);
    out
}

/// A user-authored string in the work spec must never be expanded against
/// the credentials `envFrom` loads into the same container. Before the
/// escape, a Snapshot `description` of `$(KOPIA_PASSWORD)` reached kopia as
/// the repository password and was then written to the Snapshot's status.
#[test]
fn work_spec_env_survives_kubelet_expansion_without_reading_credentials() {
    let secrets = BTreeMap::from([
        ("KOPIA_PASSWORD", "hunter2"),
        ("AWS_SECRET_ACCESS_KEY", "s3cr3t"),
    ]);
    // The port agrees with the kubelet on the cases that matter here.
    assert_eq!(kubelet_expand("$(KOPIA_PASSWORD)", &secrets), "hunter2");
    assert_eq!(
        kubelet_expand("$$(KOPIA_PASSWORD)", &secrets),
        "$(KOPIA_PASSWORD)"
    );
    assert_eq!(kubelet_expand("$(UNSET) $x $", &secrets), "$(UNSET) $x $");

    let mut ws = sample_work_spec();
    let Operation::Snapshot(op) = &mut ws.operation else {
        panic!("sample is a snapshot op");
    };
    op.description = Some("leak $(KOPIA_PASSWORD) and $(AWS_SECRET_ACCESS_KEY)".into());
    op.tags.insert("cost".into(), "$$5 $HOME $(".into());

    let job = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    let pod = job.spec.unwrap().template.spec.unwrap();
    let raw = pod.containers[0].env.as_ref().unwrap()[0]
        .value
        .clone()
        .unwrap();
    let delivered = kubelet_expand(&raw, &secrets);
    assert!(!delivered.contains("hunter2"), "{delivered}");
    assert!(!delivered.contains("s3cr3t"), "{delivered}");
    // What the mover receives is exactly the spec the controller built.
    let parsed: MoverWorkSpec = serde_json::from_str(&delivered).unwrap();
    assert_eq!(parsed, ws);
}

#[test]
fn job_env_carries_serialized_work_spec() {
    let ws = sample_work_spec();
    let job = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    let pod = job.spec.unwrap().template.spec.unwrap();
    let env = &pod.containers[0].env.as_ref().unwrap()[0];
    assert_eq!(env.name, WORK_SPEC_ENV);
    // The serialized spec round-trips back to the same MoverWorkSpec.
    let parsed: MoverWorkSpec = serde_json::from_str(env.value.as_deref().unwrap()).unwrap();
    assert_eq!(parsed, ws);
}

#[test]
fn extra_env_renders_after_the_fixed_envs_and_supports_value_from() {
    use k8s_openapi::api::core::v1::{EnvVar, EnvVarSource, SecretKeySelector};
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.extra_env = vec![EnvVar {
        name: "KOPIUR_DEST_KOPIA_PASSWORD".to_string(),
        value: None,
        value_from: Some(EnvVarSource {
            secret_key_ref: Some(SecretKeySelector {
                name: "offsite-srepl-dst-creds-0".to_string(),
                key: "KOPIA_PASSWORD".to_string(),
                optional: Some(false),
            }),
            ..Default::default()
        }),
    }];
    i.passthrough_env = vec![("RUST_LOG".to_string(), "info".to_string())];
    let job = build_job(&i).unwrap();
    let env = job.spec.unwrap().template.spec.unwrap().containers[0]
        .env
        .clone()
        .unwrap();
    let idx = |name: &str| {
        env.iter()
            .position(|e| e.name == name)
            .unwrap_or_else(|| panic!("env {name} missing"))
    };
    // The extra env is a real valueFrom entry (no literal value)...
    let dest = &env[idx("KOPIUR_DEST_KOPIA_PASSWORD")];
    assert!(dest.value.is_none(), "must ride valueFrom, never a literal");
    let sel = dest
        .value_from
        .as_ref()
        .and_then(|v| v.secret_key_ref.as_ref())
        .expect("secretKeyRef");
    assert_eq!(sel.name, "offsite-srepl-dst-creds-0");
    assert_eq!(sel.key, "KOPIA_PASSWORD");
    // ...rendered AFTER the fixed work-spec/cache envs and BEFORE passthrough.
    assert!(idx(WORK_SPEC_ENV) < idx("KOPIUR_DEST_KOPIA_PASSWORD"));
    assert!(idx("KOPIUR_DEST_KOPIA_PASSWORD") < idx("RUST_LOG"));
    // An empty extra_env changes nothing (every other mover).
    let bare = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    let bare_env = bare.spec.unwrap().template.spec.unwrap().containers[0]
        .env
        .clone()
        .unwrap();
    assert!(bare_env.iter().all(|e| e.value_from.is_none()));
}

#[test]
fn ca_bundle_rides_the_work_spec_and_grows_no_volume_or_env() {
    // Regression against the rejected mount approach (PR #364): the
    // resolved `tls.caBundleRef` PEM is INLINED in the work spec (a Job
    // env var the mover already carries), never a ConfigMap volume/mount
    // or an extra env var — a mount with `optional: false` wedges the pod
    // in ContainerCreating with no condition when the ConfigMap vanishes.
    let mut with_ca = sample_work_spec();
    with_ca.repository = DirectConnect::S3 {
        bucket: "b".into(),
        endpoint: Some("https://minio.internal".into()),
        prefix: None,
        region: None,
        disable_tls: false,
        disable_tls_verification: false,
        ambient_credentials: false,
        ca_bundle_pem: Some(
            "-----BEGIN CERTIFICATE-----\nMIIBfake\n-----END CERTIFICATE-----\n".into(),
        ),
    }
    .into();
    // Compare against the SAME S3 backend without a CA so the only delta
    // is the bundle (the fixture's filesystem repo would differ in volumes).
    let mut without_ca = sample_work_spec();
    without_ca.repository = DirectConnect::S3 {
        bucket: "b".into(),
        endpoint: Some("https://minio.internal".into()),
        prefix: None,
        region: None,
        disable_tls: false,
        disable_tls_verification: false,
        ambient_credentials: false,
        ca_bundle_pem: None,
    }
    .into();
    let job_with = build_job(&inputs(&with_ca, JobLimits::default())).unwrap();
    let job_without = build_job(&inputs(&without_ca, JobLimits::default())).unwrap();
    let pod_with = job_with.spec.unwrap().template.spec.unwrap();
    let pod_without = job_without.spec.unwrap().template.spec.unwrap();

    // Identical volume/mount/env SHAPE — the CA adds nothing pod-side.
    assert_eq!(
        pod_with.volumes.as_ref().map(Vec::len),
        pod_without.volumes.as_ref().map(Vec::len),
        "a CA bundle must not add a volume"
    );
    assert_eq!(
        pod_with.containers[0].volume_mounts.as_ref().map(Vec::len),
        pod_without.containers[0]
            .volume_mounts
            .as_ref()
            .map(Vec::len),
        "a CA bundle must not add a volume mount"
    );
    let env_names = |pod: &k8s_openapi::api::core::v1::PodSpec| -> Vec<String> {
        pod.containers[0]
            .env
            .as_ref()
            .map(|e| e.iter().map(|v| v.name.clone()).collect())
            .unwrap_or_default()
    };
    assert_eq!(
        env_names(&pod_with),
        env_names(&pod_without),
        "a CA bundle must not add an env var — it rides INSIDE the work-spec env"
    );

    // The PEM is present exactly once: inside the serialized work spec.
    let spec_env = pod_with.containers[0]
        .env
        .as_ref()
        .unwrap()
        .iter()
        .find(|e| e.name == WORK_SPEC_ENV)
        .expect("work-spec env present");
    assert!(
        spec_env
            .value
            .as_deref()
            .unwrap()
            .contains("BEGIN CERTIFICATE"),
        "the PEM must ride the work-spec env"
    );
}

/// kopia finds a kopia server's CA only through the environment, and does not remember
/// it. In the container's own environment it reaches every command, including the ones a
/// browse session execs.
#[test]
fn a_kopia_servers_ca_bundle_puts_ssl_cert_file_into_the_container() {
    let env_of = |trust: serde_json::Value| {
        let mut ws = sample_work_spec();
        ws.repository = serde_json::from_value(serde_json::json!({ "kopiaServer": {
            "url": "https://kopia:51515",
            "trust": trust,
            "login": { "username": "u", "hostname": "h" },
            "snapshotIdentity": "PerPolicy",
            "mode": "ReadWrite",
        } }))
        .unwrap();
        let job = build_job(&inputs(&ws, JobLimits::default())).unwrap();
        let pod = job.spec.unwrap().template.spec.unwrap();
        // The bundle rides the work spec: a ConfigMap volume would wedge the pod when
        // the ConfigMap is missing, and it is often not in the pod's namespace.
        assert!(pod.volumes.iter().flatten().all(|v| v.config_map.is_none()));
        pod.containers[0]
            .env
            .iter()
            .flatten()
            .find(|e| e.name == "SSL_CERT_FILE")
            .and_then(|e| e.value.clone())
    };
    assert_eq!(
        env_of(serde_json::json!({ "caBundle": { "file": "/x/ca.pem", "pem": "PEM" } })),
        Some("/x/ca.pem".to_string())
    );
    assert_eq!(env_of(serde_json::json!({ "systemRoots": {} })), None);
    // The file is on a volume every mover pod mounts writable.
    assert!(crate::env::SERVER_CA_FILE.starts_with(kopiur_kopia::env::DEFAULT_CACHE_DIR));
}
