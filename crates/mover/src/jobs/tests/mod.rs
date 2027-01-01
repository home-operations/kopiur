use super::*;

use std::collections::BTreeMap;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{
    Affinity, NodeAffinity, NodeSelector, NodeSelectorRequirement, NodeSelectorTerm,
    PodSecurityContext, SecurityContext,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kopiur_api::consts::API_VERSION;

use super::volumes::cache_volume_source;
use crate::workspec::MoverWorkSpec;
use crate::workspec::{
    DirectConnect, MoverOptions, Operation, ResolvedIdentity, SnapshotOp, TargetRef,
};

mod cache_and_scratch;
mod credentials_env;
mod job_metadata;
mod node_placement;
mod pod_metadata;
mod pod_spec;
mod security_context;
mod volumes;
mod work_spec_env;

fn sample_work_spec() -> MoverWorkSpec {
    MoverWorkSpec {
        version: 1,
        operation: Operation::Snapshot(SnapshotOp {
            stdin: None,
            source_path: "/data".into(),
            tags: BTreeMap::new(),
            policy: Default::default(),
            fail_fast: None,
            upload_limit_mb: None,
            force_hash_percent: None,
            create_extra_args: vec![],
            description: None,
        }),
        identity: ResolvedIdentity {
            username: "db".into(),
            hostname: "prod".into(),
            source_path: "/pvc/db".into(),
        },
        repository: DirectConnect::Filesystem {
            path: "/repo".into(),
        }
        .into(),
        target_ref: TargetRef {
            api_version: API_VERSION.into(),
            kind: "Snapshot".into(),
            name: "db-1".into(),
            namespace: "prod".into(),
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        cache: Default::default(),
        throttle: Default::default(),
    }
}

fn inputs(ws: &MoverWorkSpec, limits: JobLimits) -> MoverJobInputs<'_> {
    let mut labels = BTreeMap::new();
    labels.insert(
        "kopiur.home-operations.com/origin".to_string(),
        "scheduled".to_string(),
    );
    MoverJobInputs {
        name: "db-1",
        namespace: "prod",
        owner: owner_ref("Snapshot", "db-1", "uid-123"),
        work_spec: ws,
        image: DEFAULT_MOVER_IMAGE,
        image_pull_policy: None,
        image_pull_secrets: &[],
        limits,
        resources: None,
        // The caller always supplies a fully-resolved SC; default to the hardened
        // base (what `resolve_mover(None, None, …)` yields).
        security_context: kopiur_api::common::hardened_security_context(),
        pod_security_context: None,
        node_selector: None,
        tolerations: None,
        affinity: None,
        pod_labels: None,
        pod_annotations: None,
        labels,
        source_volume: None,
        repo_volume: None,
        creds_secrets: Vec::<CredsEnvFrom>::new(),
        result_configmap: None,
        service_account: Some("kopiur-operator"),
        passthrough_env: Vec::new(),
        extra_env: Vec::new(),
        annotations: Default::default(),
        cache_volume: CacheVolume::EmptyDir,
        scratch_volume: None,
        readiness_exec: None,
    }
}
