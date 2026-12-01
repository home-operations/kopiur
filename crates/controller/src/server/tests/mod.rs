use super::*;
use crate::jobs::CredsEnvFrom;
use kopiur_api::creds::CredsSecretRef;
mod creds_plan;
mod deployment;
mod errors_and_naming;
mod plan;
mod pod_security;
mod work_spec;

fn inputs<'a>(ns: &'a str, auth: ResolvedAuth) -> ServerBuildInputs<'a> {
    ServerBuildInputs {
        instance: "nas",
        namespace: ns,
        owner: None,
        extra_labels: BTreeMap::new(),
        image: "ghcr.io/home-operations/kopiur-mover:test",
        image_pull_policy: Some("IfNotPresent"),
        image_pull_secrets: &[],
        service_account: Some("kopiur-controller"),
        repository: RepositoryConnect::S3 {
            bucket: "b".into(),
            endpoint: Some("https://minio".into()),
            prefix: None,
            region: None,
            disable_tls: false,
            disable_tls_verification: false,
            ambient_credentials: false,
            ca_bundle_pem: None,
        },
        read_only: false,
        port: 51515,
        service_type: "ClusterIP",
        service_annotations: BTreeMap::new(),
        auth,
        creds_secrets: vec![CredsEnvFrom::plain("nas-creds")],
        azure_workload_identity: false,
        repo_volume: None,
        resources: None,
        security_context: None,
        pod_security_context: None,
    }
}

fn gen_auth() -> ResolvedAuth {
    ResolvedAuth::Password {
        username: "kopia".into(),
        password_secret: "nas-kopia-ui-auth".into(),
        password_key: "password".into(),
    }
}
