//! End-to-end scenarios for the `kubectl kopiur` plugin (crates/cli), exercised
//! exactly as a user runs it: the compiled `kopiur` binary as a
//! subprocess against the e2e cluster's kubeconfig.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`, skipping gracefully without
//! a cluster. Driven by `mise run //crates/e2e:test` (which also builds the
//! plugin binary). Covers the whole plugin surface:
//!
//! - `suspend`/`resume schedule` actually control SnapshotSchedule firing
//!   (resume → a scheduled Snapshot appears; suspend → firing stops), with
//!   idempotent no-op output on an already-suspended object;
//! - `snapshots list` shows a real produced snapshot with policy/origin/size,
//!   and `--policy`/`--origin`/`--repository`/`-o name|json` filters/formats work;
//! - `snapshot now --wait/--logs` runs a policy to Succeeded with real kopia
//!   stats + streamed mover logs, and exits 1 with the failure block for a
//!   deterministically-poisoned policy; `logs snapshot` returns real mover
//!   output (or the honest GC fallback);
//! - `restore`: snapshotRef×created-PVC byte round-trip (reader pod), fromPolicy
//!   on a filesystem repo, and the missing-snapshot fail-closed path;
//! - `status` aggregates real state; `doctor` passes per-check on a healthy
//!   install (incl. the LIVE dry-run webhook probe), fails actionably when the
//!   credentials Secret is deleted, and (#359) reports a Snapshot parked on a
//!   structural gate as FAIL immediately — however young — quoting the
//!   operator's own fix command, then goes green once the gate clears;
//! - `maintenance run` drives REAL quick/full runs (lastRunAt asserted — a
//!   lease yield must not pass) by name and via --repository;
//! - `migrate volsync` translates a real ReplicationSource (string `last`!),
//!   --strict refuses unmappables, --apply'd objects reconcile (proven by a
//!   snapshot through the translated policy), --resolve-secrets refuses the
//!   password placeholder; the fork-kopia path ADOPTS a seeded repository in
//!   place (no placeholder, Repository connects without create, the seeded
//!   snapshot is discovered with its identity intact, and the next snapshot
//!   CONTINUES that identity);
//! - `ls`/`cat`/`download` through a read-only session pod (byte-exact,
//!   mutating exec refused), `session end` GC, and the `--local` transport via
//!   a port-forwarded MinIO;
//! - missing objects yield non-zero exits with actionable what/why/fix errors.

#![cfg(all(unix, feature = "e2e"))]

use std::time::Duration;

use kube::Api;
use kube::api::{DeleteParams, ListParams, PostParams};
use serde::de::DeserializeOwned;

use kopiur_api::{Repository, Snapshot, SnapshotPolicy, SnapshotSchedule};
use kopiur_e2e::cli::run_cli;
use kopiur_e2e::{E2E_NAMESPACE, Need, World, default_timeout, poll_interval, wait_until};

mod browse;
mod doctor;
mod maintenance;
mod migrate_volsync;
mod migrate_volsync_kopia;
mod restore;
mod snapshot_now;
mod suspend_and_list;

/// Deserialize a CR from a JSON literal into its typed kube object.
fn cr<T: DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).expect("CR JSON deserializes into typed object")
}

const REPO: &str = "e2e-cli";
const BUCKET: &str = "kopiur-cli";
const POLICY: &str = "e2e-cli-pol";
const S3_CREDS: &str = "kopia-s3-creds";

fn repository_json() -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": REPO, "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "s3": {
                "bucket": BUCKET,
                "endpoint": "minio.kopiur-e2e.svc.cluster.local:9000",
                "region": "us-east-1",
                "tls": { "disableTls": true },
                "auth": { "secretRef": { "name": S3_CREDS, "namespace": E2E_NAMESPACE } }
            }},
            "encryption": {
                "passwordSecretRef": { "name": S3_CREDS, "key": "KOPIA_PASSWORD" }
            },
            "create": { "enabled": true }
        }
    })
}

fn policy_json() -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": POLICY, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": REPO },
            "sources": [ { "pvc": { "name": "e2e-src" } } ],
            // e2e-src is a statically-provisioned (non-CSI) hostPath PVC; copyMethod
            // now defaults to Snapshot, which would fail preflight against it.
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 }
        }
    })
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

/// Delete an object if it exists and wait until it is fully gone (finalizers
/// included), so a rerun against a dirty/reused cluster starts clean.
async fn delete_and_wait_gone<K>(api: &Api<K>, name: &str)
where
    K: kube::Resource + Clone + DeserializeOwned + serde::Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    let _ = api.delete(name, &DeleteParams::default()).await;
    wait_until(
        &format!("{name} deleted"),
        default_timeout(),
        poll_interval(),
        || async { Ok(api.get_opt(name).await?.is_none().then_some(())) },
    )
    .await
    .unwrap_or_else(|e| panic!("leftover {name} should delete: {e}"));
}

/// Idempotently provision the shared CLI fixtures (S3 repository → Ready, and
/// the policy over `e2e-src`), so the two CLI tests are order-independent.
async fn ensure_cli_fixtures(client: &kube::Client) {
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = repos
        .create(&PostParams::default(), &cr(repository_json()))
        .await;
    wait_phase(&repos, REPO, "Ready")
        .await
        .expect("repository Ready");
    let _ = policies
        .create(&PostParams::default(), &cr(policy_json()))
        .await;
}

/// Minimal VolSync CRD (schema-preserving) — enough for the migration e2e to
/// create/read ReplicationSources without installing VolSync itself.
fn volsync_crd_json(kind: &str, plural: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "apiextensions.k8s.io/v1",
        "kind": "CustomResourceDefinition",
        "metadata": { "name": format!("{plural}.volsync.backube") },
        "spec": {
            "group": "volsync.backube",
            "names": { "kind": kind, "plural": plural, "singular": kind.to_lowercase() },
            "scope": "Namespaced",
            "versions": [{
                "name": "v1alpha1",
                "served": true,
                "storage": true,
                "schema": { "openAPIV3Schema": {
                    "type": "object",
                    "x-kubernetes-preserve-unknown-fields": true
                }}
            }]
        }
    })
}

/// Apply the minimal schema-preserving VolSync CRDs and wait until they are
/// Established — shared by the restic and fork-kopia migration scenarios.
async fn ensure_volsync_crds(client: &kube::Client) {
    use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
    use kube::api::{Patch, PatchParams};

    let crds: Api<CustomResourceDefinition> = Api::all(client.clone());
    let params = PatchParams::apply("kopiur-e2e").force();
    for (kind, plural) in [
        ("ReplicationSource", "replicationsources"),
        ("ReplicationDestination", "replicationdestinations"),
    ] {
        let crd: CustomResourceDefinition =
            serde_json::from_value(volsync_crd_json(kind, plural)).unwrap();
        crds.patch(
            &format!("{plural}.volsync.backube"),
            &params,
            &Patch::Apply(&crd),
        )
        .await
        .expect("apply VolSync CRD");
    }
    wait_until(
        "VolSync CRDs established",
        default_timeout(),
        poll_interval(),
        || async {
            let ok = crds
                .get_opt("replicationsources.volsync.backube")
                .await?
                .and_then(|c| c.status)
                .map(|s| {
                    s.conditions
                        .unwrap_or_default()
                        .iter()
                        .any(|c| c.type_ == "Established" && c.status == "True")
                })
                .unwrap_or(false);
            Ok(ok.then_some(()))
        },
    )
    .await
    .expect("CRDs establish");
}
