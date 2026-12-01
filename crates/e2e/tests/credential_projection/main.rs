//! End-to-end credential projection: the opt-in `spec.credentialProjection` that
//! lets the operator copy a repository's credential Secret(s) into the namespace
//! where a mover Job runs, so users with many namespaces don't have to pre-create
//! the Secret everywhere.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`, skipping gracefully without a
//! cluster. Driven by `mise run //crates/e2e:test`. The decisive fixture is the
//! `kopiur-e2e-proj` namespace (`Need::ProjectionNs`): it has a source + dest PVC
//! but, unlike the other workload namespaces, **no** credentials Secret — so a
//! mover there can only run if the operator projects the repository's Secret in.
//! `credentialProjection` is a consumer-side opt-in, so it is exercised on each of
//! the three consumers (`SnapshotPolicy`, `Restore`, `Maintenance`).
//!
//! Scenarios, asserting real operator output:
//!
//! 1. **SnapshotPolicy projection ON → Snapshot succeeds where no creds Secret exists,
//!    and the copy is reclaimed when the run ends.** The operator projects a
//!    kopiur-managed `<backup>-creds-0` Secret, the mover runs to `Succeeded`, and the
//!    copy is then deleted and the reap stamped on `status.cleanup.credsReapedAt`.
//! 2. **SnapshotPolicy projection OFF → Snapshot blocks (guards the default).** The
//!    Secret is absent, so the Snapshot stays `Pending` with `CredentialsAvailable=False`.
//! 3. **Restore projection ON → Restore Completes, and the copy is reclaimed
//!    (#812).** A projection-on Snapshot seeds a snapshot; a projection-on `Restore`
//!    then restores it into the creds-less namespace, projecting its own
//!    `<restore>-restore-creds-0` Secret, which is deleted once the run is over.
//!    A populator `Restore` is reclaimed between claims and projected again for
//!    the next one.
//! 4. **Maintenance projection ON → creds projected.** A projection-on `Maintenance`
//!    for a shared `ClusterRepository` gets `<maint>-maint-creds-0` projected (owned
//!    by the Maintenance) so its mover can run `kopia maintenance`.
//! 5. **Stable name across runs (#231 guard).** Two manual maintenance runs of ONE
//!    Maintenance leave exactly ONE projected Secret, named for the CR — the per-run
//!    naming of versions ≤ 0.7.1 minted a new copy per run, forever.
//! 6. **Copies do not accumulate across runs (#240 guard).** Two backups from one
//!    policy leave ZERO projected copies behind.
//! 7. **Deletion survives a policy deleted first (#255 guard).** A `deletionPolicy:
//!    Delete` Snapshot whose `SnapshotPolicy` is deleted BEFORE it still releases its
//!    cleanup finalizer — the delete Job re-projects against the opt-in pinned into
//!    `status.resolved.credentialProjection` at run time.
//!
//! 8. **A browse session gets its own copy, which goes with the session.** `ls` on a
//!    projection-on snapshot in the creds-less namespace starts a session Job that
//!    names `<job>-creds-0`; the operator writes it, owned by the Job, the listing
//!    succeeds, and ending the session takes the copy with it. A namespace outside
//!    `allowedNamespaces` is refused with that reason at once, and fixing it lets a
//!    retry through. With the repository's `allowed` turned off, a new session is
//!    refused, naming that setting.
//!
//! Scenario 7 is the ordering the others structurally cannot catch: every one of them
//! deletes the Snapshot before the policy, keeping the recipe alive exactly as long as
//! the delete path happens to need it. That is not a property of the operator — it is a
//! property of the test order.
//!
//! A projected copy holds live repository credentials, so its lifetime is the mover
//! Job's, NOT the consuming CR's. Scenarios 1 and 6 are the ones that pin this: the
//! ownerRef assertions (`assert_projected_owned_by`) prove the copy is correctly owned,
//! which was true of every copy in a leaking cluster — a `Snapshot` is a per-run CR
//! retained for the whole GFS window, so waiting for ownerRef GC meant waiting months.
//! Assert the population, not the name.

#![cfg(all(unix, feature = "e2e"))]

use kube::api::{DeleteParams, Patch, PatchParams, PostParams};
use kube::{Api, ResourceExt};
use serde::de::DeserializeOwned;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{Secret, ServiceAccount};
use k8s_openapi::api::rbac::v1::RoleBinding;

use kopiur_api::{ClusterRepository, Maintenance, Restore, Snapshot, SnapshotPolicy};
use kopiur_e2e::cli::run_cli;
use kopiur_e2e::consts::{PROJECTION_NS, SECRET_S3_CREDS};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, default_timeout, poll_interval, wait_until};

mod backup;
mod browse_session;
mod maintenance;
mod restore;
mod snapshot_deletion;

/// The chart-minted mover identity (release name `kopiur` → `kopiur-mover`).
const MOVER_NAME: &str = "kopiur-mover";
/// In-cluster MinIO endpoint (plain HTTP via `tls.disableTls`).
const S3_ENDPOINT: &str = "minio.kopiur-e2e.svc.cluster.local:9000";

fn cr<T: DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).expect("CR JSON deserializes into typed object")
}

/// A cluster-scoped S3 `ClusterRepository` whose creds live in the operator
/// namespace, opened to all namespaces. Cross-namespace credential projection is
/// fail-closed (ADR-0005 §8): it requires BOTH the consumer opt-in
/// (`spec.credentialProjection.enabled` on the `SnapshotPolicy`/`Restore`/
/// `Maintenance`) AND this owner-side allow (`credentialProjection.allowed: true`).
/// These scenarios exercise the projection-ON path, so the owner must allow it; the
/// fail-closed (allowed=false) path is covered in `adr_0004_0005.rs`.
fn s3_cluster_repository_json(name: &str, bucket: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "ClusterRepository",
        "metadata": { "name": name },
        "spec": {
            "backend": { "s3": {
                "bucket": bucket,
                "endpoint": S3_ENDPOINT,
                "region": "us-east-1",
                "tls": { "disableTls": true },
                "auth": { "secretRef": { "name": SECRET_S3_CREDS, "namespace": E2E_NAMESPACE } }
            }},
            "encryption": {
                "passwordSecretRef": {
                    "name": SECRET_S3_CREDS, "namespace": E2E_NAMESPACE, "key": "KOPIA_PASSWORD"
                }
            },
            "create": { "enabled": true },
            "allowedNamespaces": { "all": true },
            "credentialProjection": { "allowed": true }
        }
    })
}

/// A `SnapshotPolicy` whose `credentialProjection.enabled = project` decides whether
/// the operator copies the repo's creds into this namespace for its backup movers.
fn backup_config_json(ns: &str, name: &str, repo_name: &str, project: bool) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "repository": { "kind": "ClusterRepository", "name": repo_name },
            "sources": [ { "pvc": { "name": "e2e-src" } } ],
            // e2e-src is a statically-provisioned (non-CSI) hostPath PVC; copyMethod
            // now defaults to Snapshot, which would fail preflight against it.
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 },
            "credentialProjection": { "enabled": project }
        }
    })
}

fn backup_json(ns: &str, name: &str, config: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": name, "namespace": ns },
        "spec": { "policyRef": { "name": config }, "deletionPolicy": "Retain" }
    })
}

/// Wait for a kopiur-managed projected credential Secret in `ns` that is
/// controller-owned by the consuming CR `owner_kind`/`owner_name` and carries the
/// password key. Matched by **ownerReference**, not by name: the stable per-CR name
/// varies by consumer kind (`<snapshot>-creds-N`, `<restore>-restore-creds-N`,
/// `<maint>-maint-creds-N`). The valid same-namespace controller ownerRef is the GC
/// contract (Kubernetes reaps the copy with its owner).
async fn assert_projected_owned_by(
    client: &kube::Client,
    ns: &str,
    owner_kind: &str,
    owner_name: &str,
) {
    let secrets: Api<Secret> = Api::namespaced(client.clone(), ns);
    wait_until(
        &format!("projected Secret owned by {owner_kind}/{owner_name} in {ns}"),
        default_timeout(),
        poll_interval(),
        || async {
            let list = secrets.list(&Default::default()).await?;
            let found = list.items.into_iter().any(|s| {
                let owned = s.metadata.owner_references.as_ref().is_some_and(|os| {
                    os.iter().any(|o| {
                        o.kind == owner_kind && o.name == owner_name && o.controller == Some(true)
                    })
                });
                let managed = s
                    .metadata
                    .labels
                    .as_ref()
                    .and_then(|l| l.get("app.kubernetes.io/managed-by"))
                    .map(String::as_str)
                    == Some("kopiur");
                let has_pw = s
                    .data
                    .as_ref()
                    .is_some_and(|d| d.contains_key("KOPIA_PASSWORD"));
                owned && managed && has_pw
            });
            Ok(found.then_some(()))
        },
    )
    .await
    .unwrap_or_else(|e| {
        panic!("{owner_kind} {owner_name} must project a credential Secret into {ns}: {e}")
    });
}

/// Poll a namespaced CR until `status.phase == want_phase`.
async fn wait_phase<K>(api: &Api<K>, name: &str, want_phase: &str) -> anyhow::Result<()>
where
    K: kube::Resource + Clone + DeserializeOwned + serde::Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    wait_until(
        &format!("{name} phase={want_phase}"),
        default_timeout(),
        poll_interval(),
        || async {
            match api.get_opt(name).await? {
                Some(obj) => {
                    let v = serde_json::to_value(&obj).unwrap_or_default();
                    let phase = v
                        .get("status")
                        .and_then(|s| s.get("phase"))
                        .and_then(|p| p.as_str())
                        .unwrap_or("");
                    Ok((phase == want_phase).then_some(()))
                }
                None => Ok(None),
            }
        },
    )
    .await
}

async fn status_json<K>(api: &Api<K>, name: &str) -> serde_json::Value
where
    K: kube::Resource + Clone + DeserializeOwned + serde::Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    match api.get_opt(name).await.ok().flatten() {
        Some(obj) => serde_json::to_value(&obj)
            .ok()
            .and_then(|v| v.get("status").cloned())
            .unwrap_or(serde_json::Value::Null),
        None => serde_json::Value::Null,
    }
}

async fn assert_mover_rbac_minted(client: &kube::Client, ns: &str) {
    let sas: Api<ServiceAccount> = Api::namespaced(client.clone(), ns);
    let rbs: Api<RoleBinding> = Api::namespaced(client.clone(), ns);
    wait_until(
        &format!("ServiceAccount {ns}/{MOVER_NAME} minted"),
        default_timeout(),
        poll_interval(),
        || async { sas.get_opt(MOVER_NAME).await.map(|o| o.map(|_| ())) },
    )
    .await
    .unwrap_or_else(|e| panic!("mover ServiceAccount must be minted in {ns}: {e}"));
    wait_until(
        &format!("RoleBinding {ns}/{MOVER_NAME} minted"),
        default_timeout(),
        poll_interval(),
        || async { rbs.get_opt(MOVER_NAME).await.map(|o| o.map(|_| ())) },
    )
    .await
    .unwrap_or_else(|e| panic!("mover RoleBinding must be minted in {ns}: {e}"));
}
