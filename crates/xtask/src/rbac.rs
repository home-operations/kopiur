//! RBAC manifest generation (ADR-0003 §4.12).
//!
//! The operator's permissions are expressed as a set of `PolicyRule`s, each
//! block documented inline. We emit two install flavours.
//!
//! Cluster-scoped (`deploy/rbac/operator-clusterrole.yaml`): a `ClusterRole` +
//! `ServiceAccount` + `ClusterRoleBinding` for the default cluster-wide install.
//! Includes the cluster-scoped `clusterrepositories` CRD and the
//! `serviceaccounts` create/get used to mint per-namespace mover SAs.
//!
//! Namespaced (`deploy/rbac/operator-role.yaml`): a `Role` + `ServiceAccount` +
//! `RoleBinding` for the namespaced-install mode (§4.11/§4.12), with the same
//! rules minus the cluster-scoped bits (`clusterrepositories`, `serviceaccounts`
//! minting) that don't apply when the operator is confined to a single
//! namespace.
//!
//! k8s-openapi structs don't carry `apiVersion`/`kind` as fields, so we
//! serialize to a `serde_json::Value` and splice those in from the `Resource`
//! trait constants before rendering YAML — exactly the shape `kubectl apply`
//! expects.

use anyhow::{Context, Result};
use k8s_openapi::Resource;
use k8s_openapi::api::rbac::v1::PolicyRule;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use serde::Serialize;

use crate::artifact::{Artifact, RBAC_HEADER};

/// Operator identity used across the generated manifests.
const SA_NAME: &str = "kopiur-controller";
const CLUSTERROLE_NAME: &str = "kopiur-controller";
const ROLE_NAME: &str = "kopiur-controller";
const DEFAULT_NAMESPACE: &str = "kopiur-system";

/// The dedicated, least-privilege mover role (§4.12). Bound to a per-namespace
/// `kopiur-mover` ServiceAccount by a controller-minted RoleBinding; the SA and
/// binding are created at runtime, so only the role itself is shipped here.
const MOVER_CLUSTERROLE_NAME: &str = "kopiur-mover";
/// The dedicated snapshot-replication mover role (issue #368). The replication
/// mover creates and DELETES `Snapshot` CRs (copy-CR reconciliation + pruning),
/// verbs the generic `kopiur-mover` role must NEVER hold: a compromised generic
/// mover pod holding namespace-wide Snapshot delete could erase every backup
/// record in its namespace. So those verbs live on this separate role, bound
/// only to the equally dedicated `kopiur-snapshot-replication-mover`
/// ServiceAccount the controller mints per namespace for snapshot-replication
/// Jobs alone (`io::ensure_snapshot_replication_mover_identity`).
const SNAPSHOT_REPLICATION_MOVER_NAME: &str = "kopiur-snapshot-replication-mover";
/// The dedicated stream-source mover role.
///
/// A `stream` source execs a command in a running workload pod, which needs
/// `pods/exec` — a verb the generic `kopiur-mover` role must NEVER hold: every
/// mover Job in the namespace runs as that SA, so granting it there would let any
/// backup Job run arbitrary commands in any pod in the namespace. Same separation,
/// and same reasoning, as the snapshot-replication role above: the verbs live on
/// this role, bound only to the dedicated `kopiur-stream-mover` ServiceAccount the
/// controller mints for stream Jobs (`io::ensure_stream_mover_identity`).
///
/// `resourceNames` cannot narrow this further: the pod name is not known until the
/// selector resolves at run time, and RBAC has no label-selector form. The scope
/// bound is therefore the NAMESPACE (the RoleBinding is namespace-local), which is
/// why the feature additionally requires a cluster-admin namespace opt-in.
const STREAM_MOVER_NAME: &str = "kopiur-stream-mover";
/// The dedicated central mover role (`ClusterRepository.spec.execution.mode:
/// Central`).
///
/// A central mover runs in the operator namespace and patches the status of the
/// object it works for in a workload namespace: the `Snapshot` it backs up or
/// pins, the `Restore` it populates, or the `SnapshotPolicy` it verifies. Its
/// ONE ServiceAccount is therefore bound in every namespace that uses central
/// execution. It holds those three status subresources and nothing else: the
/// generic mover role's `configmaps` verbs and its other status kinds, summed
/// over every such namespace, would hand one pod a cluster-wide write the
/// in-namespace model never grants.
///
/// Cluster install only: central execution spans two namespaces, which a
/// namespaced install's Role cannot.
const CENTRAL_MOVER_NAME: &str = "kopiur-central-mover";
/// Name of the leader-election Role + RoleBinding the cluster artifact pairs
/// with its ClusterRole (the Lease is namespace-local; see [`leader_election_rules`](rules::leader_election_rules)).
const LEADER_ROLE_NAME: &str = "kopiur-leader-election";
/// Default election Lease name (`KOPIUR_LEASE_NAME` unset — off-chart runs).
/// Matches `kopiur_controller::config::DEFAULT_LEASE_NAME`.
const DEFAULT_LEASE_NAME: &str = "kopiur-leader";
const MOVER_ROLE_NAME: &str = "kopiur-mover";

/// CRD plurals whose `.status` the mover PATCHes (the dynamic `targetRef` kinds).
/// Deliberately excludes `snapshotschedules`, which the mover never touches.
const MOVER_STATUS_CRDS: &[&str] = &[
    "snapshots",
    "restores",
    "repositories",
    "clusterrepositories",
    "maintenances",
    // The replication mover PATCHes RepositoryReplication/status (ADR-0005 §13(d)),
    // and the verify mover PATCHes snapshotpolicies/status (ADR-0005 §4) — both
    // covered here.
    "snapshotpolicies",
    "repositoryreplications",
    // The snapshot-replication mover PATCHes SnapshotReplication/status at the
    // end of a run (issue #368).
    "snapshotreplications",
];

const KOPIA_GROUP: &str = "kopiur.home-operations.com";

/// Default names of the webhook configurations and serving Secret for the
/// self-managed-TLS RBAC (`webhook.tls.mode: self`). These match the chart's
/// helpers for the default release: `{fullname}-validating`/`-mutating` and the
/// `webhook.tls.secretName` default. The Helm templates re-derive them from the
/// release; the shipped static artifacts use the default-release names.
const WEBHOOK_VALIDATING_CONFIG: &str = "kopiur-validating";
const WEBHOOK_MUTATING_CONFIG: &str = "kopiur-mutating";
const WEBHOOK_TLS_SECRET: &str = "kopiur-webhook-tls";

/// All 9 CRD plurals in `kopiur.home-operations.com`. `clusterrepositories` is cluster-scoped.
pub(crate) const NAMESPACED_CRDS: &[&str] = &[
    "repositories",
    "snapshotpolicies",
    "snapshots",
    "snapshotschedules",
    "restores",
    "maintenances",
    "repositoryreplications",
    "snapshotreplications",
];
pub(crate) const CLUSTER_CRDS: &[&str] = &["clusterrepositories"];

fn verbs(vs: &[&str]) -> Vec<String> {
    vs.iter().map(|s| s.to_string()).collect()
}

fn rule(api_groups: &[&str], resources: &[String], vs: &[&str]) -> PolicyRule {
    PolicyRule {
        api_groups: Some(api_groups.iter().map(|s| s.to_string()).collect()),
        resources: Some(resources.to_vec()),
        verbs: verbs(vs),
        ..Default::default()
    }
}

/// Like [`rule`] but scoped to specific `resourceNames` (least privilege). Use
/// only with verbs that honor names (`get`/`update`/`patch`/`delete`, and
/// `impersonate` on `users`/`groups`/`userextras`) — `create`, `list`, and
/// `watch` are NOT name-scopable and would be denied.
fn rule_named(
    api_groups: &[&str],
    resources: &[String],
    vs: &[&str],
    names: &[String],
) -> PolicyRule {
    PolicyRule {
        api_groups: Some(api_groups.iter().map(|s| s.to_string()).collect()),
        resources: Some(resources.to_vec()),
        verbs: verbs(vs),
        resource_names: Some(names.to_vec()),
        ..Default::default()
    }
}

mod controller;
mod rules;
mod ui;

use controller::{
    cluster_artifact, mover_cluster_artifact, mover_namespaced_artifact, namespaced_artifact,
};
use ui::ui_artifact;
pub use ui::{
    UI_AGGREGATE_LABEL, UiAnonymous, ui_browse_rules, ui_doctor_role_rules, ui_editor_rules,
    ui_rules, ui_viewer_rules,
};

/// Splice `apiVersion`/`kind` into a serialized k8s-openapi object and render
/// it as a YAML document body (no leading header).
fn render<T: Serialize + Resource>(obj: &T) -> Result<String> {
    let mut value = serde_json::to_value(obj).context("serializing RBAC object")?;
    let map = value
        .as_object_mut()
        .context("RBAC object did not serialize to a JSON object")?;
    map.insert("apiVersion".into(), T::API_VERSION.into());
    map.insert("kind".into(), T::KIND.into());
    let yaml = crate::yaml::to_string(&value).context("rendering RBAC object to YAML")?;
    Ok(yaml)
}

/// Join several rendered documents with `---` under a single header.
fn document(parts: &[String]) -> String {
    let body = parts
        .iter()
        .map(|p| p.trim_end())
        .collect::<Vec<_>>()
        .join("\n---\n");
    format!("{RBAC_HEADER}{body}\n")
}

fn metadata(name: &str, namespace: Option<&str>) -> ObjectMeta {
    ObjectMeta {
        name: Some(name.to_string()),
        namespace: namespace.map(str::to_string),
        labels: Some(std::collections::BTreeMap::from([(
            "app.kubernetes.io/name".to_string(),
            "kopiur".to_string(),
        )])),
        ..Default::default()
    }
}

/// Generate the cluster-scoped RBAC artifact.
/// All RBAC artifacts.
pub fn artifacts() -> Result<Vec<Artifact>> {
    Ok(vec![
        cluster_artifact()?,
        namespaced_artifact()?,
        mover_cluster_artifact()?,
        mover_namespaced_artifact()?,
        ui_artifact()?,
    ])
}
