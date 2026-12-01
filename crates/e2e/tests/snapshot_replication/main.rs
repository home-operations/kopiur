//! e2e: `SnapshotReplication` (issue #368) — **logical** (snapshot-level)
//! replication between two real repository CRs via `kopia snapshot migrate`.
//!
//! Where `RepositoryReplication` (tests/replication/) mirrors *blobs* to an
//! inline destination backend reusing the source password, these scenarios
//! prove the snapshot-level story end-to-end: two independent filesystem
//! repositories with their own passwords, copies materialized as
//! `origin: replicated` `Snapshot` CRs at the destination, catalog-refresh
//! dedup (a copy never comes back as a `discovered` row), idempotent re-runs,
//! coexistence with the destination's own direct backups (GFS isolation in both
//! directions — the #368 consolidation claim), identity selection + `latestOnly`,
//! `mirrorSource` pruning, and `suspend`.
//!
//! ## Destination mount path (`/repo-dst`)
//!
//! An fs→fs replication mover mounts BOTH repositories in ONE pod: the source
//! read-only at its `backend.path`, the destination read-write at its own
//! `backend.path`. Two repos both at the default `/repo` would put two volumes
//! at one `mountPath` — so every destination repo here pins
//! `backend.filesystem.path: /repo-dst` (the same workaround the
//! `RepositoryReplication` sibling uses for its inline destination). kopia
//! writes the repo at the PVC *root* regardless of the mount path, so
//! verifiers over the same subpath still read it at the default `/repo`.
//! NOTE (operator-side observation, reported with this suite): nothing at
//! admission rejects the colliding same-path fs→fs shape — the webhook's
//! `backend_target_key` deliberately keys filesystem targets by *volume*, not
//! path — even though `spawn_snapshot_replication_job` assumes "the webhook
//! keeps [paths] from colliding".
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`. Skips gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

// `common` is shared by every e2e binary; from `tests/<bin>/main.rs` it sits one
// directory up.
#[path = "../common/mod.rs"]
mod common;
use common::*;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use kube::api::{DeleteParams, ListParams, Patch, PatchParams};
use kube::{Api, Client, ResourceExt};

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::ConfigMap;

use kopiur_api::consts::{
    CONFIG_LABEL, ORIGIN_LABEL, REPOSITORY_UID_LABEL, SNAPSHOT_ID_LABEL, SNAPSHOT_REPLICATION_LABEL,
};
use kopiur_api::{Repository, Snapshot, SnapshotPolicy, SnapshotReplication};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, consts, default_timeout, poll_interval, wait_until};

mod coexistence;
mod history_copy;
mod run_control;
mod selection;

/// In-pod mount path every DESTINATION repository pins (see module docs).
const DEST_REPO_PATH: &str = "/repo-dst";

/// Single-flight Job selector for a `SnapshotReplication`'s mover Jobs. The
/// component value is a wire contract with the CONTROLLER crate
/// (`SNAPSHOT_REPLICATION_COMPONENT`) — a deliberate literal here, like the
/// `replication` selector in tests/replication/: an accidental rename must
/// fail this suite.
fn srepl_job_selector(name: &str) -> String {
    format!("app.kubernetes.io/component=snapshot-replication,{SNAPSHOT_REPLICATION_LABEL}={name}")
}

/// This replication's copy `Snapshot` CRs at the destination — the exact
/// three-label conjunction the mover stamps at birth AND uses as its pruning
/// candidate set (labels-at-birth contract).
async fn copy_rows(client: &Client, repl: &str, dest_uid: &str) -> Vec<Snapshot> {
    let api: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let selector = format!(
        "{SNAPSHOT_REPLICATION_LABEL}={repl},{ORIGIN_LABEL}=replicated,{REPOSITORY_UID_LABEL}={dest_uid}"
    );
    api.list(&ListParams::default().labels(&selector))
        .await
        .map(|l| l.items)
        .unwrap_or_default()
}

/// The kopia snapshot id recorded on a `Snapshot` (`status.snapshot.kopiaSnapshotID`).
fn kopia_id(s: &Snapshot) -> String {
    serde_json::to_value(s)
        .unwrap_or_default()
        .pointer("/status/snapshot/kopiaSnapshotID")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// A copy CR's `status.copiedFrom.sourceManifestId` (the SOURCE-side lineage).
fn copied_from_source_id(s: &Snapshot) -> String {
    serde_json::to_value(s)
        .unwrap_or_default()
        .pointer("/status/copiedFrom/sourceManifestId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// Wait until `status.lastReplicated` is a non-empty string, returning the FULL
/// status observed in that same poll — so the `lastRun` counters asserted by the
/// caller are the ones that accompanied that `lastReplicated`, not a later run's.
async fn wait_last_replicated(
    repls: &Api<SnapshotReplication>,
    name: &str,
    what: &str,
) -> serde_json::Value {
    wait_until(what, default_timeout(), poll_interval(), || async {
        let s = status_json(repls, name).await;
        let ok = s
            .get("lastReplicated")
            .and_then(|v| v.as_str())
            .is_some_and(|t| !t.is_empty());
        Ok(ok.then_some(s))
    })
    .await
    .unwrap_or_else(|e| panic!("{what}: {e}"))
}

/// Provision an fs destination repository over its own `subpath` at
/// [`DEST_REPO_PATH`] with `creds_secret`, merged with `extra_spec`, and wait
/// for it to bootstrap Ready.
async fn ensure_dest_repo(
    client: &Client,
    name: &str,
    subpath: &str,
    creds_secret: &str,
    extra_spec: serde_json::Value,
) {
    ensure_repo(client, subpath).await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &repos,
        &cr(repository_json_with(
            name,
            subpath,
            DEST_REPO_PATH,
            creds_secret,
            extra_spec,
        )),
        "create destination Repository",
    )
    .await;
    wait_phase(&repos, name, "Ready")
        .await
        .expect("destination repository should bootstrap to Ready");
}
