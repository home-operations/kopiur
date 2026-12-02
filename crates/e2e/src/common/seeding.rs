//! Seeded repositories and workloads: an already-snapshotted repo, an empty policy,
//! the workload source PVC and the long-running producer pod.

use super::*;

use anyhow::Context as _;
use kopiur_api::consts::{ORIGIN_LABEL, REPOSITORY_UID_LABEL};
use kube::api::ListParams;

use crate::builders::SeedStep;

/// Bootstrap a fresh ReadOnly verifier `Repository` over `subpath` and return its
/// observed `status.storageStats.snapshotCount` (the catalog-scan count). Used to
/// prove whether a kopia snapshot exists in the repo.
pub async fn observed_snapshot_count(client: &Client, verifier: &str, subpath: &str) -> i64 {
    observed_snapshot_count_with_creds(client, verifier, subpath, CREDS_SECRET).await
}

/// Like [`observed_snapshot_count`], but connecting with a scenario-owned
/// credentials Secret — for repositories whose password is NOT the shared
/// `kopia-creds` one (e.g. the different-password `SnapshotReplication`
/// destination).
pub async fn observed_snapshot_count_with_creds(
    client: &Client,
    verifier: &str,
    subpath: &str,
    creds_secret: &str,
) -> i64 {
    // The verifier connects to the SAME isolated repo dir as the writer (same subpath
    // ⇒ same PVC); ensure it exists (idempotent) in case the verifier runs first.
    ensure_repo(client, subpath).await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = repos
        .create(
            &PostParams::default(),
            // ReadOnly + create disabled: only ever CONNECTS to the existing repo and
            // scans its catalog (never writes/maintains).
            &cr(repository_json_with(
                verifier,
                subpath,
                consts::ISOLATED_REPO_PATH,
                creds_secret,
                serde_json::json!({ "mode": "ReadOnly", "create": { "enabled": false } }),
            )),
        )
        .await;
    wait_phase(&repos, verifier, "Ready")
        .await
        .expect("verifier Repository should connect+scan to Ready");
    let count = wait_until(
        &format!("verifier {verifier} reports a snapshotCount"),
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&repos, verifier).await;
            Ok(s.pointer("/storageStats/snapshotCount")
                .and_then(|v| v.as_i64()))
        },
    )
    .await
    .unwrap_or_else(|_| panic!("verifier {verifier} should report storageStats.snapshotCount"));
    let _ = repos.delete(verifier, &DeleteParams::default()).await;
    count
}

/// Create a workload-namespace source PVC bound to a fresh hostPath PV over the shared
/// `/kopiur-e2e/src` dir (a hostPath PV binds 1:1 to a PVC).
pub async fn ensure_workload_source(client: &Client, ns: &str, label: &str) {
    use crate::apply::{Fixture, apply_all};
    use crate::builders;
    let pv = format!("kopiur-e2e-src-{label}");
    let fixtures: Vec<Fixture> = vec![
        builders::hostpath_pv(&pv, consts::HOSTPATH_SRC, "1Gi").into(),
        builders::static_pvc(ns, consts::PVC_SRC, &pv, "1Gi").into(),
    ];
    apply_all(client, &fixtures)
        .await
        .expect("provision workload-namespace source PV/PVC");
}

/// Seed a `Repository` + `SnapshotPolicy` + `Snapshot` over `subpath`, returning once
/// the Snapshot has Succeeded (a real snapshot to restore/operate on).
pub async fn ensure_seed(client: &Client, repo: &str, policy: &str, backup: &str, subpath: &str) {
    ensure_repo(client, subpath).await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    if repos.get_opt(repo).await.ok().flatten().is_none() {
        let _ = repos
            .create(
                &PostParams::default(),
                &cr(repository_json(repo, subpath, serde_json::json!({}))),
            )
            .await;
    }
    wait_phase(&repos, repo, "Ready")
        .await
        .expect("seed repo Ready");
    if policies.get_opt(policy).await.ok().flatten().is_none() {
        let _ = policies
            .create(
                &PostParams::default(),
                &cr(snapshot_policy_json(
                    E2E_NAMESPACE,
                    policy,
                    "Repository",
                    repo,
                    serde_json::json!({}),
                )),
            )
            .await;
    }
    if backups.get_opt(backup).await.ok().flatten().is_none() {
        let _ = backups
            .create(
                &PostParams::default(),
                &cr(snapshot_json(
                    E2E_NAMESPACE,
                    backup,
                    policy,
                    serde_json::json!({}),
                )),
            )
            .await;
    }
    wait_phase(&backups, backup, "Succeeded")
        .await
        .expect("seed Snapshot Succeeded");
}

/// Like [`ensure_seed`] but with NO snapshot: a Ready filesystem `Repository` over an
/// isolated, never-snapshotted `subpath` plus a `SnapshotPolicy`. A `fromPolicy` restore
/// against `policy` therefore resolves to NO snapshot — the deploy-or-restore
/// (`onMissingSnapshot: Continue`) case. Use a dedicated `subpath` so no other scenario's
/// snapshot leaks into this policy's identity. Idempotent.
pub async fn ensure_empty_policy(client: &Client, repo: &str, policy: &str, subpath: &str) {
    ensure_repo(client, subpath).await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    if repos.get_opt(repo).await.ok().flatten().is_none() {
        let _ = repos
            .create(
                &PostParams::default(),
                &cr(repository_json(repo, subpath, serde_json::json!({}))),
            )
            .await;
    }
    wait_phase(&repos, repo, "Ready")
        .await
        .expect("empty-policy repo Ready");
    if policies.get_opt(policy).await.ok().flatten().is_none() {
        let _ = policies
            .create(
                &PostParams::default(),
                &cr(snapshot_policy_json(
                    E2E_NAMESPACE,
                    policy,
                    "Repository",
                    repo,
                    serde_json::json!({}),
                )),
            )
            .await;
    }
}

// --- stream-source producer pods (#451) -------------------------------------

/// A long-lived pod that plays the part of the database: it just sleeps, and a
/// `stream` source (or a `streamExec` restore target) execs a command inside it.
///
/// Shared rather than inline in `stream_sources.rs` because more than one
/// scenario needs one — and specifically because the multi-match scenario needs
/// TWO pods carrying the SAME `app` label, which only works if both are built
/// the same way. `labels.app` is the pod's own `name` by default; use
/// [`ensure_producer_labeled`] to put several pods behind one selector.
pub fn producer_pod(ns: &str, name: &str, app_label: &str) -> k8s_openapi::api::core::v1::Pod {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": { "name": name, "namespace": ns, "labels": { "app": app_label } },
        "spec": {
            "restartPolicy": "Never",
            "containers": [{
                "name": "db",
                "image": consts::BUSYBOX_IMAGE,
                "imagePullPolicy": "IfNotPresent",
                "command": ["sleep", "3600"],
            }],
        },
    }))
    .expect("producer pod")
}

/// Create (idempotently) a producer pod whose `app` label is its own name, and
/// wait for it to reach `Running`.
pub async fn ensure_producer(client: &Client, name: &str) {
    ensure_producer_labeled(client, name, name).await;
}

/// [`ensure_producer`] with an explicit `app` label, so several pods can sit
/// behind ONE selector — the multi-match refusal has no other way to be set up.
pub async fn ensure_producer_labeled(client: &Client, name: &str, app_label: &str) {
    let pods: Api<k8s_openapi::api::core::v1::Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    if pods.get_opt(name).await.ok().flatten().is_none() {
        let _ = pods
            .create(
                &PostParams::default(),
                &producer_pod(E2E_NAMESPACE, name, app_label),
            )
            .await;
    }
    wait_until(
        &format!("{name} Running"),
        default_timeout(),
        poll_interval(),
        || async {
            Ok(pods
                .get_opt(name)
                .await?
                .and_then(|p| p.status.and_then(|s| s.phase))
                .filter(|ph| ph == "Running")
                .map(|_| ()))
        },
    )
    .await
    .unwrap_or_else(|e| panic!("the producer pod {name} should reach Running: {e}"));
}

/// Delete a producer pod and wait until it is gone.
///
/// Load-bearing for the multi-match scenario: the e2e binary runs
/// `--test-threads=1`, so a second same-labelled pod left behind would make every
/// LATER scenario's selector match two pods and fail for the wrong reason.
pub async fn drop_producer(client: &Client, name: &str) {
    let pods: Api<k8s_openapi::api::core::v1::Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = pods
        .delete(name, &DeleteParams::default().grace_period(0))
        .await;
    let _ = wait_until(
        &format!("{name} gone"),
        default_timeout(),
        poll_interval(),
        || async { Ok(pods.get_opt(name).await?.is_none().then_some(())) },
    )
    .await;
}

/// Run a foreign kopia seeder pod ([`crate::builders::foreign_kopia_pod`]) to
/// completion in [`E2E_NAMESPACE`] — the shared
/// [`crate::apply::run_foreign_seeder`], expect-wrapped for test flow. It is how a
/// test plants repository history that kopiur did NOT produce.
pub async fn run_seeder(client: &Client, name: &str, steps: &[SeedStep<'_>]) {
    crate::apply::run_foreign_seeder(client, E2E_NAMESPACE, name, steps)
        .await
        .unwrap_or_else(|e| panic!("foreign kopia seeder pod {name}: {e:#}"));
}

/// A repository's `origin: discovered` catalog rows in `ns`, selected by the dedup
/// labels the catalog scan stamps (`origin=discovered` + the repository UID).
///
/// Returns the LIST error instead of swallowing it, so each caller states its own
/// policy: inside a poll loop `.unwrap_or_default()` (an apiserver blip retries);
/// in a post-wait assertion `.expect("list discovered Snapshots")` (a blip panics
/// loudly rather than reading as a misleading wrong-count failure).
pub async fn discovered_rows(
    client: &Client,
    ns: &str,
    repo_uid: &str,
) -> anyhow::Result<Vec<Snapshot>> {
    let api: Api<Snapshot> = Api::namespaced(client.clone(), ns);
    let selector = discovered_selector(repo_uid);
    let list = api
        .list(&ListParams::default().labels(&selector))
        .await
        .with_context(|| {
            format!(
                "list discovered Snapshots in namespace {ns} (selector {selector}); \
                 check the apiserver is reachable and the e2e client may list snapshots"
            )
        })?;
    Ok(list.items)
}

/// The label selector [`discovered_rows`] lists by.
pub fn discovered_selector(repo_uid: &str) -> String {
    format!("{ORIGIN_LABEL}=discovered,{REPOSITORY_UID_LABEL}={repo_uid}")
}

/// The kopia snapshot id recorded on a `Snapshot`
/// (`status.snapshot.kopiaSnapshotID`), or `""` if absent.
pub fn snapshot_kopia_id(s: &Snapshot) -> String {
    serde_json::to_value(s)
        .unwrap_or_default()
        .pointer("/status/snapshot/kopiaSnapshotID")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// The `username@hostname:sourcePath` identity recorded on a discovered/adopted
/// row (`status.snapshot.identity`); absent parts render empty.
pub fn row_identity(s: &Snapshot) -> String {
    let v = serde_json::to_value(s).unwrap_or_default();
    let id = v
        .pointer("/status/snapshot/identity")
        .cloned()
        .unwrap_or_default();
    format!(
        "{}@{}:{}",
        id.get("username").and_then(|x| x.as_str()).unwrap_or(""),
        id.get("hostname").and_then(|x| x.as_str()).unwrap_or(""),
        id.get("sourcePath").and_then(|x| x.as_str()).unwrap_or(""),
    )
}

#[cfg(test)]
mod tests;
