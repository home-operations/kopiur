use super::*;

// Formerly in scope via the flat `server/mod.rs`.
use super::reconcile::map_server_secret_error;
use crate::jobs::CredsEnvFrom;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::PodSecurityContext;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kopiur_api::creds::CredsSecretRef;
use kopiur_mover::serve::{ServerAuthSpec, ServerWorkSpec};
use kopiur_mover::workspec::RepositoryConnect;
use std::collections::BTreeMap;
mod creds_plan;
mod deployment;
mod errors_and_naming;
mod legacy_reap;
mod legacy_settle;
mod plan;
mod pod_security;
mod settle_quiet;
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
