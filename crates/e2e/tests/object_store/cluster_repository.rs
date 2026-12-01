//! S3 `ClusterRepository` admission and defaults.

use super::*;

/// A status condition's human-readable `message` by `type`, or `None`.
fn condition_message(status: &serde_json::Value, type_: &str) -> Option<String> {
    condition_field(status, type_, "message")
}

/// ClusterRepository parity for the bootstrap safety properties — the cluster-scoped
/// kind is the one that broke in production (a `ClusterRepository` pointing at an
/// uninitialized bucket with `create.enabled` off failed with a bare, unactionable
/// `NotFound`). Two cases, both on the SHARED mover bootstrap path:
///
/// A. **Not initialized, create disabled.** A `ClusterRepository` (`create: false`)
///    against the always-empty `kopiur-guard` bucket ends `Failed` with an
///    actionable `RepositoryNotInitialized` condition — reason + message naming
///    `spec.create.enabled: true` — NOT a bare kopia `NotFound`.
/// B. **Safe-create guard.** A wrong-password `ClusterRepository` against a bucket
///    that already holds a repo ends `Failed` with reason `AuthFailure` and leaves
///    the existing repository untouched (never recreates over it).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn clusterrepository_not_initialized_and_safe_create_guard() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio])
        .await
        .expect("provision MinIO + buckets");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());

    // --- A. Not-initialized + create disabled → actionable RepositoryNotInitialized.
    let not_init = "e2e-crepo-not-init";
    crepos
        .create(
            &PostParams::default(),
            &cr(s3_cluster_repository_json(
                not_init,
                "kopiur-guard",
                "kopia-s3-creds",
                false,
            )),
        )
        .await
        .expect("create connect-only ClusterRepository");
    wait_phase(&crepos, not_init, "Failed")
        .await
        .expect("uninitialized ClusterRepository with create disabled must end Failed");
    let ni = status_json(&crepos, not_init).await;
    assert_eq!(
        condition_status(&ni, "Bootstrapped").as_deref(),
        Some("False"),
        "must carry Bootstrapped=False, got {ni}"
    );
    // The whole point of the fix: a dedicated, actionable reason — not a bare kopia
    // NotFound — on the cluster-scoped kind that actually broke in production.
    assert_eq!(
        condition_reason(&ni, "Bootstrapped").as_deref(),
        Some("RepositoryNotInitialized"),
        "uninitialized repo with create off must surface RepositoryNotInitialized, got {ni}"
    );
    let ni_msg = condition_message(&ni, "Bootstrapped").unwrap_or_default();
    assert!(
        ni_msg.contains("spec.create.enabled: true"),
        "the condition must tell the operator how to fix it, got: {ni_msg}"
    );

    // --- B. Safe-create guard: initialize a dedicated bucket, then a wrong-password
    //     ClusterRepository against it must Fail without recreating over the repo.
    let good = "e2e-crepo-init";
    crepos
        .create(
            &PostParams::default(),
            &cr(s3_cluster_repository_json(
                good,
                "kopiur-crepo-guard",
                "kopia-s3-creds",
                true,
            )),
        )
        .await
        .expect("create initializing ClusterRepository");
    wait_phase(&crepos, good, "Ready")
        .await
        .expect("ClusterRepository should bootstrap to Ready");
    let good_uid = status_json(&crepos, good)
        .await
        .get("uniqueId")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    assert!(
        good_uid.as_deref().is_some_and(|s| !s.is_empty()),
        "the initialized ClusterRepository must carry a real uniqueId"
    );

    let bad = "e2e-crepo-badpw";
    crepos
        .create(
            &PostParams::default(),
            &cr(s3_cluster_repository_json(
                bad,
                "kopiur-crepo-guard",
                "kopia-s3-badpw",
                true,
            )),
        )
        .await
        .expect("create wrong-password ClusterRepository");
    wait_phase(&crepos, bad, "Failed")
        .await
        .expect("wrong-password ClusterRepository must end Failed (existing repo not recreated)");
    let guard = status_json(&crepos, bad).await;
    assert_eq!(
        condition_reason(&guard, "Bootstrapped").as_deref(),
        Some("AuthFailure"),
        "wrong-password ClusterRepository must carry Bootstrapped reason=AuthFailure, got {guard}"
    );
    // The original repository is untouched: same uniqueId, still Ready.
    let still = status_json(&crepos, good).await;
    assert_eq!(
        still.get("phase").and_then(|v| v.as_str()),
        Some("Ready"),
        "existing ClusterRepository must remain Ready after the wrong-password attempt, got {still}"
    );
    assert_eq!(
        still
            .get("uniqueId")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        good_uid,
        "the existing repository's uniqueId must be unchanged (never recreated), got {still}"
    );

    // Best-effort cleanup (cluster-scoped objects persist across reused clusters).
    let _ = crepos.delete(not_init, &DeleteParams::default()).await;
    let _ = crepos.delete(good, &DeleteParams::default()).await;
    let _ = crepos.delete(bad, &DeleteParams::default()).await;
}

/// #232: a `ClusterRepository` whose secret refs carry NO `namespace` must reconcile.
///
/// The CRD documents `namespace` as "absent = same namespace as the referrer", but a
/// `ClusterRepository` is cluster-scoped and HAS no namespace — so the reconciler used to
/// refuse the object outright ("encryption.passwordSecretRef.namespace is required"),
/// contradicting its own schema and leaving users stuck. It now defaults to the operator's
/// namespace (`KOPIUR_NAMESPACE`), the same rule `spec.maintenance.namespace` already used,
/// and the namespace where a chart install's repository Secret conventionally lives.
///
/// This is the reporter's manifest, minus the namespaces: the e2e credential Secret already
/// lives in the operator namespace, so the repo must reach `Ready` untouched. Pre-fix, the
/// reconcile loops on a structural validation error and never bootstraps.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install + MinIO"]
async fn cluster_repository_defaults_secret_namespace_to_operator_namespace() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Minio]).await.expect("fixtures");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());

    let name = "e2e-crepo-defaultns";
    let _ = crepos.delete(name, &DeleteParams::default()).await;

    // Note what is NOT here: no `namespace` on either secret ref. The operator's own
    // namespace is where the harness put `kopia-s3-creds`.
    crepos
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "ClusterRepository",
                "metadata": { "name": name },
                "spec": {
                    "backend": { "s3": {
                        "bucket": "kopiur-crepo-defaultns",
                        "endpoint": "minio.kopiur-e2e.svc.cluster.local:9000",
                        "region": "us-east-1",
                        "tls": { "disableTls": true },
                        "auth": { "secretRef": { "name": "kopia-s3-creds" } }
                    }},
                    "encryption": {
                        "passwordSecretRef": { "name": "kopia-s3-creds", "key": "KOPIA_PASSWORD" }
                    },
                    "create": { "enabled": true },
                    "allowedNamespaces": { "all": true }
                }
            })),
        )
        .await
        .expect("create namespace-less ClusterRepository");

    wait_phase(&crepos, name, "Ready")
        .await
        .expect("a ClusterRepository with no secret-ref namespaces bootstraps against the operator namespace");

    let status = status_json(&crepos, name).await;
    assert!(
        status
            .get("uniqueId")
            .and_then(|v| v.as_str())
            .is_some_and(|u| !u.is_empty()),
        "the repository is really initialized (a pinned uniqueId), got {status}"
    );

    let _ = crepos.delete(name, &DeleteParams::default()).await;
}
