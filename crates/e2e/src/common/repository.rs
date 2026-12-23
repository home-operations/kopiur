//! Repository / policy / snapshot CR builders and the isolated per-subpath repo PVC.

use super::*;

/// Provision the isolated per-`subpath` repo PV/PVC (idempotent), so a filesystem
/// `Repository`/`ClusterRepository` over `subpath` gets its OWN kopia repo (the PVC
/// root). See the module docs for why a shared PVC + `path` subdir does not isolate.
pub async fn ensure_repo(client: &Client, subpath: &str) {
    consts::assert_repo_subpath_is_seeded(subpath);
    use crate::apply::{Fixture, apply_all};
    use crate::builders;
    let pv = consts::isolated_repo_pv(subpath);
    let pvc = consts::isolated_repo_pvc(subpath);
    let host = consts::isolated_repo_hostpath(subpath);
    let fixtures: Vec<Fixture> = vec![
        builders::hostpath_pv(&pv, &host, "1Gi").into(),
        builders::static_pvc(E2E_NAMESPACE, &pvc, &pv, "1Gi").into(),
    ];
    apply_all(client, &fixtures)
        .await
        .unwrap_or_else(|e| panic!("provision isolated repo PV/PVC for subpath {subpath}: {e}"));
}

/// Provision the isolated per-`subpath` repo PVC in an arbitrary namespace `ns` (over
/// the same hostPath repo dir as [`ensure_repo`]), so a consumer mover that runs in
/// `ns` — a `ClusterRepository` backup runs in the CONSUMER namespace, where it mounts
/// the repository's filesystem PVC by name — can mount the repo. The PV name is keyed
/// by `ns` so multiple namespaces can each bind the shared hostPath (hostPath PVs bind
/// 1:1 to a PVC). Idempotent.
pub async fn ensure_repo_in_ns(client: &Client, subpath: &str, ns: &str) {
    consts::assert_repo_subpath_is_seeded(subpath);
    use crate::apply::{Fixture, apply_all};
    use crate::builders;
    let pv = format!("{}-{ns}", consts::isolated_repo_pv(subpath));
    let pvc = consts::isolated_repo_pvc(subpath);
    let host = consts::isolated_repo_hostpath(subpath);
    let fixtures: Vec<Fixture> = vec![
        builders::hostpath_pv(&pv, &host, "1Gi").into(),
        builders::static_pvc(ns, &pvc, &pv, "1Gi").into(),
    ];
    apply_all(client, &fixtures)
        .await
        .unwrap_or_else(|e| panic!("provision repo PVC in ns {ns} for subpath {subpath}: {e}"));
}

/// A namespaced filesystem `Repository` over its OWN isolated repo hostPath (keyed by
/// `subpath`), with the given extra `spec` fields merged in. Callers must
/// [`ensure_repo`]`(subpath)` first.
pub fn repository_json(
    name: &str,
    subpath: &str,
    extra_spec: serde_json::Value,
) -> serde_json::Value {
    repository_json_with(
        name,
        subpath,
        consts::ISOLATED_REPO_PATH,
        CREDS_SECRET,
        extra_spec,
    )
}

/// Like [`repository_json`], but with an explicit in-pod mount `path` and
/// credentials Secret (key `KOPIA_PASSWORD`), so a scenario can give a
/// repository its OWN password and/or a non-default mount path.
///
/// The `path` knob matters when TWO filesystem repositories meet in ONE mover
/// pod (a `SnapshotReplication` fs→fs run mounts the source read-only AND the
/// destination read-write): both defaulting to `/repo` would put two volumes at
/// one `mountPath`. kopia writes the repo at the PVC *root* regardless of the
/// mount path (same fact the `RepositoryReplication` e2e relies on), so a
/// verifier over the same `subpath` at the default `/repo` still reads a repo
/// written under a different `path`.
pub fn repository_json_with(
    name: &str,
    subpath: &str,
    path: &str,
    creds_secret: &str,
    extra_spec: serde_json::Value,
) -> serde_json::Value {
    merge_spec(
        serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Repository",
            "metadata": { "name": name, "namespace": E2E_NAMESPACE },
            "spec": {
                "backend": { "filesystem": { "path": path, "volume": { "pvc": { "name": consts::isolated_repo_pvc(subpath) } } } },
                "encryption": { "passwordSecretRef": { "name": creds_secret, "key": "KOPIA_PASSWORD" } },
                "create": { "enabled": true }
            }
        }),
        extra_spec,
    )
}

/// A cluster-scoped filesystem `ClusterRepository` over its OWN isolated repo hostPath
/// (keyed by `subpath`), opened to all namespaces, with extra `spec` fields merged in.
/// Callers must [`ensure_repo`]`(subpath)` first.
pub fn cluster_repository_json(
    name: &str,
    subpath: &str,
    extra_spec: serde_json::Value,
) -> serde_json::Value {
    merge_spec(
        serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "ClusterRepository",
            "metadata": { "name": name },
            "spec": {
                "backend": { "filesystem": { "path": consts::ISOLATED_REPO_PATH, "volume": { "pvc": { "name": consts::isolated_repo_pvc(subpath) } } } },
                "encryption": { "passwordSecretRef": { "name": CREDS_SECRET, "namespace": E2E_NAMESPACE, "key": "KOPIA_PASSWORD" } },
                "create": { "enabled": true },
                "allowedNamespaces": { "all": true }
            }
        }),
        extra_spec,
    )
}

/// Merge `extra` (an object of **bare spec fields**) into `base["spec"]`.
///
/// `extra` is the CONTENTS of `spec`, not a `{"spec": {...}}` wrapper. Passing
/// the wrapper is silently catastrophic and is rejected here on purpose: it
/// lands as `spec.spec`, which serde drops on the way into the typed object
/// (unknown fields are ignored) and which the apiserver would prune from a
/// structural schema anyway. The CR is then created successfully carrying the
/// BASE spec, so the test exercises the default policy while believing it
/// configured something — the failure surfaces much later as "the feature does
/// not work", with nothing in any log pointing at the overlay. That is exactly
/// how the #351 e2e first failed in CI.
pub fn merge_spec(mut base: serde_json::Value, extra: serde_json::Value) -> serde_json::Value {
    assert!(
        base.get("spec").is_some(),
        "merge_spec merges into a full CR's `spec`; the base has no `spec` key, so the \
         overlay would be silently dropped — pass the CR, or extend the spec object directly"
    );
    if let (Some(spec), serde_json::Value::Object(more)) = (base.get_mut("spec"), extra) {
        assert!(
            !more.contains_key("spec"),
            "merge_spec takes the CONTENTS of spec, not a {{\"spec\": ...}} wrapper — \
             a wrapped overlay is silently dropped and the test would run against the \
             default spec"
        );
        let serde_json::Value::Object(s) = spec else {
            panic!("spec must be an object");
        };
        s.extend(more);
    }
    base
}

/// A `SnapshotPolicy` over the shared `e2e-src` source PVC, referencing `repo`.
///
/// Pins `copyMethod: Direct` explicitly — `e2e-src` is a statically-provisioned
/// (hostPath-backed, non-CSI) PVC, and `copyMethod` now defaults to `Snapshot`, which
/// would fail preflight (`SourceNotCSIProvisioned`) against it. Callers that need CSI
/// staging (e.g. `copy_methods/`) override `copyMethod` via `extra_spec`, which
/// [`merge_spec`] applies on top of this base.
pub fn snapshot_policy_json(
    ns: &str,
    name: &str,
    repo_kind: &str,
    repo: &str,
    extra_spec: serde_json::Value,
) -> serde_json::Value {
    snapshot_policy_json_for_pvc(ns, name, repo_kind, repo, "e2e-src", extra_spec)
}

/// Like [`snapshot_policy_json`], but over the source PVC `src_pvc` instead of the
/// shared `e2e-src`. `src_pvc` must be a statically-provisioned (non-CSI) PVC unless
/// `extra_spec` overrides `copyMethod` (the base pins `Direct`).
pub fn snapshot_policy_json_for_pvc(
    ns: &str,
    name: &str,
    repo_kind: &str,
    repo: &str,
    src_pvc: &str,
    extra_spec: serde_json::Value,
) -> serde_json::Value {
    merge_spec(
        serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "SnapshotPolicy",
            "metadata": { "name": name, "namespace": ns },
            "spec": {
                "repository": { "kind": repo_kind, "name": repo },
                "sources": [ { "pvc": { "name": src_pvc } } ],
                "copyMethod": "Direct",
                "retention": { "keepLatest": 5 }
            }
        }),
        extra_spec,
    )
}

/// A MULTI-repository `SnapshotPolicy` (#368 Feature B) over the shared
/// `e2e-src` source: `spec.repositories` lists the given namespaced
/// `Repository` names in order. Same defaults as [`snapshot_policy_json`]
/// (`copyMethod: Direct` for the non-CSI `e2e-src` PVC, `keepLatest: 5`),
/// with `extra_spec` merged on top via [`merge_spec`] (bare spec fields, no
/// `{"spec": ...}` wrapper — see the merge_spec docs for why the wrapper is
/// silently catastrophic).
///
/// Callers should read the created CR back and assert
/// `spec.repositories.len()` — the same discipline as
/// `multi_pvc_group::assert_selector_landed`: a policy that quietly kept a
/// single-repo shape (e.g. the field pruned by a stale CRD schema) produces
/// one child and fails far away from the real fault.
pub fn multi_repo_policy_json(
    ns: &str,
    name: &str,
    repos: &[&str],
    extra_spec: serde_json::Value,
) -> serde_json::Value {
    let repositories: Vec<serde_json::Value> = repos
        .iter()
        .map(|r| serde_json::json!({ "kind": "Repository", "name": r }))
        .collect();
    merge_spec(
        serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "SnapshotPolicy",
            "metadata": { "name": name, "namespace": ns },
            "spec": {
                "repositories": repositories,
                "sources": [ { "pvc": { "name": "e2e-src" } } ],
                "copyMethod": "Direct",
                "retention": { "keepLatest": 5 }
            }
        }),
        extra_spec,
    )
}

/// A `Snapshot` referencing `policy` (default `deletionPolicy: Retain`).
///
/// Carries the `kopiur.home-operations.com/config=<policy>` label — the same label a
/// `SnapshotSchedule` puts on the snapshots it creates — so the snapshot is visible to
/// its policy's GFS retention (which lists by that label). A manually-created snapshot
/// without it is outside retention by design.
pub fn snapshot_json(
    ns: &str,
    name: &str,
    policy: &str,
    extra_spec: serde_json::Value,
) -> serde_json::Value {
    merge_spec(
        serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Snapshot",
            "metadata": {
                "name": name,
                "namespace": ns,
                "labels": { "kopiur.home-operations.com/config": policy }
            },
            "spec": { "policyRef": { "name": policy }, "deletionPolicy": "Retain" }
        }),
        extra_spec,
    )
}

/// A MANUAL `Snapshot` referencing `policy`, WITHOUT the
/// `kopiur.home-operations.com/config` label — so it sits outside its policy's GFS
/// retention population (unlike [`snapshot_json`]) and retention can never reap it.
///
/// No `deletionPolicy` is set: it comes only from `extra_spec` (e.g.
/// `json!({"deletionPolicy": "Retain"})`), otherwise the produced default (`Delete`)
/// applies — so whether deleting the CR deletes the kopia snapshot is always the
/// caller's explicit choice.
pub fn snapshot_json_unlabelled(
    ns: &str,
    name: &str,
    policy: &str,
    extra_spec: serde_json::Value,
) -> serde_json::Value {
    merge_spec(
        serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Snapshot",
            "metadata": { "name": name, "namespace": ns },
            "spec": { "policyRef": { "name": policy } }
        }),
        extra_spec,
    )
}

/// `{"deletionPolicy": "Retain"}` — the `extra_spec` most manual e2e Snapshots pass
/// to [`snapshot_json_unlabelled`] so the kopia snapshot survives CR deletion.
pub fn retain() -> serde_json::Value {
    serde_json::json!({ "deletionPolicy": "Retain" })
}

#[cfg(test)]
mod tests;
