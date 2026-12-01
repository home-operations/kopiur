//! e2e: **multi-cluster shared-repository support** (M7a) — the user-visible
//! proof that N clusters can safely share one kopia repository once
//! `identityDefaults.cluster` is set.
//!
//! Everything exercised here is implemented on this branch: M0a identity-aware
//! matchers; M0b kopia-retention neutralization; M1/M5 `identityDefaults.cluster`
//! on both repository kinds (`<ns>.<cluster>` default hostname); M2/M5 the
//! repository-edit identity guard; M3/M4 `catalog.foreignSnapshots`
//! Ignore/Fallback + identity-aware placement + `foreignSnapshotCount`; M6 the
//! cluster-qualified maintenance lease with `ownerAliases`/`RestampPolicy::
//! OwnFormatsOnly` + ReadOnly owner-stamp gating + `--readonly` bootstrap connect.
//!
//! The foreign writer is `builders::foreign_kopia_pod` — raw `kopia` (the mover
//! image's binary) run as sequential initContainers against the e2e MinIO,
//! simulating a PEER cluster (or a legacy pre-cluster-identity writer) that
//! kopiur never produced. Every scenario forces a DETERMINISTIC catalog
//! scan/bootstrap-recycle via a spec-change bump (never a `periodicRefresh`
//! timer): a spec edit always bumps `metadata.generation`, which
//! `bootstrap_recycle_due`/`scan_due` honor unconditionally (independent of
//! `periodicRefresh`), so the rescan is immediate and the exact-count
//! assertions below can never race a background timer.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`. Skips gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::api::events::v1::Event;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::{Api, Client, ResourceExt};
use serde::de::DeserializeOwned;

use kopiur_api::{ClusterRepository, Maintenance, Restore, Snapshot, SnapshotPolicy};
use kopiur_e2e::builders::{self, SeedStep};
use kopiur_e2e::{
    E2E_NAMESPACE, Need, World, apply, apply_secret, consts, default_timeout, ensure_namespace,
    poll_interval, wait, wait_until,
};

mod catalog_placement;
mod identity_matching;
mod maintenance_ownership;

/// Deserialize a CR from a JSON literal into its typed kube object.
fn cr<T: DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).expect("CR JSON deserializes into typed object")
}

/// Poll a CR until `status.phase == want_phase`.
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

/// Read a CR's `status` as JSON (or `null` if absent).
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

/// Run a foreign seeder pod to completion (the shared
/// [`kopiur_e2e::apply::run_foreign_seeder`], expect-wrapped for test flow).
async fn run_seeder(client: &Client, name: &str, steps: &[SeedStep<'_>]) {
    kopiur_e2e::apply::run_foreign_seeder(client, E2E_NAMESPACE, name, steps)
        .await
        .expect("foreign kopia seeder");
}

/// A `ClusterRepository` against the shared in-cluster MinIO, with a cluster
/// identity ([`kopiur_api::common::IdentityDefaults::cluster`]) and a tenancy
/// gate. `maintenance_enabled` is `false` for the placement/catalog scenarios
/// (a/b/c/e/f) — nothing there exercises maintenance, and disabling it keeps
/// the bootstrap from stamping/restamping a maintenance owner or reconciling a
/// managed `Maintenance` CR that no assertion reads (pure noise); it is left
/// default-on (`true`) for d1/d2, where the managed lease IS the point.
fn crepo_json(
    name: &str,
    bucket: &str,
    cluster: &str,
    allowed_namespaces: serde_json::Value,
    create: bool,
    maintenance_enabled: bool,
    catalog: Option<serde_json::Value>,
) -> serde_json::Value {
    let mut spec = serde_json::json!({
        "backend": { "s3": {
            "bucket": bucket,
            "endpoint": consts::MINIO_ENDPOINT,
            "region": "us-east-1",
            "tls": { "disableTls": true },
            "auth": { "secretRef": { "name": consts::SECRET_S3_CREDS, "namespace": E2E_NAMESPACE } }
        }},
        "encryption": {
            "passwordSecretRef": {
                "name": consts::SECRET_S3_CREDS, "namespace": E2E_NAMESPACE, "key": "KOPIA_PASSWORD"
            }
        },
        "create": { "enabled": create },
        "allowedNamespaces": allowed_namespaces,
        "identityDefaults": { "cluster": cluster },
        "maintenance": { "enabled": maintenance_enabled }
    });
    if let Some(c) = catalog {
        spec["catalog"] = c;
    }
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "ClusterRepository",
        "metadata": { "name": name },
        "spec": spec
    })
}

/// Patch a harmless, always-DIFFERENT `catalog.retain.maxAgeDays` value onto a
/// `ClusterRepository` to bump `metadata.generation` deterministically — this
/// forces a bootstrap-Job recycle (`bootstrap_recycle_due`'s generation arm)
/// and a fresh catalog scan (`scan_due`'s generation arm) on the NEXT
/// reconcile, regardless of `catalog.periodicRefresh` (which stays off/unset
/// throughout this file — see the module docs for why a spec-change bump is
/// used instead of a timer everywhere in this file).
async fn bump_catalog(crepos: &Api<ClusterRepository>, name: &str, max_age_days: i64) {
    crepos
        .patch(
            name,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "spec": { "catalog": { "retain": { "maxAgeDays": max_age_days } } }
            })),
        )
        .await
        .expect("bump catalog.retain.maxAgeDays to force a deterministic rescan");
}

/// This repository CR's discovered rows in `ns`, via the dedup labels the
/// catalog scan stamps (`origin=discovered` + the repository UID).
async fn discovered_rows(client: &Client, ns: &str, repo_uid: &str) -> Vec<Snapshot> {
    let api: Api<Snapshot> = Api::namespaced(client.clone(), ns);
    let selector = format!(
        "kopiur.home-operations.com/origin=discovered,\
         kopiur.home-operations.com/repository-uid={repo_uid}"
    );
    api.list(&ListParams::default().labels(&selector))
        .await
        .expect("list discovered Snapshots")
        .items
}

/// Wait until this repository's `status.catalog.discoveredBackupCount` reaches
/// `want` exactly (counts can pass through intermediate values mid-scan).
async fn wait_discovered_count(crepos: &Api<ClusterRepository>, name: &str, want: i64) {
    wait_until(
        &format!("{name} discoveredBackupCount={want}"),
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(crepos, name).await;
            let n = s
                .pointer("/catalog/discoveredBackupCount")
                .and_then(|v| v.as_i64())
                .unwrap_or(-1);
            Ok((n == want).then_some(()))
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{name} should reach discoveredBackupCount={want}: {e}"));
}
