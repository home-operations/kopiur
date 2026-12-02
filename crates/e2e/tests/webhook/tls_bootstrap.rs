//! The self-managed webhook TLS bootstraps and gates admission.

use super::*;

/// Names the chart renders for release "kopiur" (the e2e release).
const WEBHOOK_SECRET: &str = "kopiur-webhook-tls";
const VALIDATING_CONFIG: &str = "kopiur-validating";
const MUTATING_CONFIG: &str = "kopiur-mutating";

/// A SnapshotPolicy whose single source names NEITHER a pvc NOR a selector. This
/// passes the CRD structural schema (both are optional) but the shared
/// `api::validate` validator the webhook runs rejects it — so it exercises the
/// admission *logic*, not just the cert plumbing.
fn invalid_backup_config(name: &str) -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "any" },
            "sources": [ {} ],
            "retention": { "keepLatest": 5 }
        }
    }))
    .expect("SnapshotPolicy JSON deserializes")
}

/// A SnapshotPolicy whose mover sets BOTH `securityContext` and
/// `inheritSecurityContextFrom`. This used to be webhook-rejected as mutually exclusive; the
/// two are adjacent merge layers (`inherited ⊂ explicit`), so admission must now ACCEPT it.
fn mover_inherit_plus_explicit_backup_config(name: &str) -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "any" },
            "sources": [ { "pvc": { "name": "data" } } ],
            "retention": { "keepLatest": 5 },
            "mover": {
                "securityContext": { "runAsUser": 1000 },
                "inheritSecurityContextFrom": { "workloadSelector": { "podSelector": { "matchLabels": { "app": "x" } } } }
            }
        }
    }))
    .expect("SnapshotPolicy JSON deserializes")
}

#[tokio::test]
#[ignore = "requires a kind cluster with the operator installed (mise //crates/e2e:test)"]
async fn self_managed_webhook_tls_bootstraps_and_gates_admission() {
    let Some(world) = World::connect().await else {
        return; // no cluster: graceful no-op
    };
    let client = world.client().clone();

    // 1. The controller mints the serving Secret (tls + ca material).
    let secrets: Api<Secret> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    wait_until(
        "webhook serving Secret minted with tls + ca material",
        default_timeout(),
        poll_interval(),
        || async {
            let Some(s) = secrets.get_opt(WEBHOOK_SECRET).await? else {
                return Ok(None);
            };
            let data = s.data.unwrap_or_default();
            let has = |k: &str| data.get(k).is_some_and(|b| !b.0.is_empty());
            Ok((has("tls.crt") && has("tls.key") && has("ca.crt")).then_some(()))
        },
    )
    .await
    .expect("webhook TLS Secret should be minted by the controller");

    // 2. The caBundle is injected into BOTH webhook configurations.
    wait_until(
        "caBundle injected into the validating + mutating webhook configs",
        default_timeout(),
        poll_interval(),
        || async {
            let ok_v = validating_has_ca_bundle(&client).await?;
            let ok_m = mutating_has_ca_bundle(&client).await?;
            Ok((ok_v && ok_m).then_some(()))
        },
    )
    .await
    .expect("caBundle should be injected into both webhook configurations");

    // 3. A valid CR is admitted. Under failurePolicy=Fail this proves the API
    //    server reached the webhook over TLS and trusted its cert.
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = "webhook-admit-ok";
    let _ = repos.delete(name, &DeleteParams::default()).await; // clean any leftover
    repos
        .create(&PostParams::default(), &valid_repository(name))
        .await
        .expect("a valid Repository must be ADMITTED — failure here means the API server could not reach/trust the self-managed webhook");
    // Don't let it linger reconciling against absent infra.
    let _ = repos.delete(name, &DeleteParams::default()).await;

    // 4. An invalid CR is rejected BY THE WEBHOOK (admission logic runs).
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let bad = "webhook-deny";
    let _ = configs.delete(bad, &DeleteParams::default()).await;
    let err = configs
        .create(&PostParams::default(), &invalid_backup_config(bad))
        .await
        .expect_err("a source with neither pvc nor selector must be DENIED by the webhook");
    let msg = err.to_string();
    assert!(
        msg.contains("denied the request") || msg.to_lowercase().contains("admission"),
        "rejection should come from the admission webhook, got: {msg}"
    );
    let _ = configs.delete(bad, &DeleteParams::default()).await;

    // 5. A mover that sets BOTH securityContext and inheritSecurityContextFrom is ACCEPTED:
    //    they are adjacent merge layers (explicit overrides inherited field-wise, and stands
    //    in alone when inheritance cannot resolve a pod), not competing sources. This asserts
    //    the relaxation reaches a live cluster — a unit test on `validate_mover` alone cannot
    //    prove the deployed webhook stopped rejecting it.
    let merged_mover = "webhook-allow-inherit-plus-explicit";
    let _ = configs.delete(merged_mover, &DeleteParams::default()).await;
    configs
        .create(
            &PostParams::default(),
            &mover_inherit_plus_explicit_backup_config(merged_mover),
        )
        .await
        .expect("securityContext + inheritSecurityContextFrom must be ACCEPTED by the webhook");
    let _ = configs.delete(merged_mover, &DeleteParams::default()).await;

    // 6. A RepositoryReplication mover that sets inheritSecurityContextFrom is DENIED. A
    //    replication mover copies blobs repo->repo and never reads a workload's files, so
    //    there is no workload identity to take — and the reconciler never resolves the field.
    //    It used to be accepted and silently dropped: the manifest claimed the mover ran as
    //    the workload, and it did not.
    let repls: Api<RepositoryReplication> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let bad_repl = "webhook-deny-repl-inherit";
    let _ = repls.delete(bad_repl, &DeleteParams::default()).await;
    let err = repls
        .create(&PostParams::default(), &replication_with_inherit(bad_repl))
        .await
        .expect_err("inheritSecurityContextFrom on a replication mover must be DENIED");
    let msg = err.to_string();
    assert!(
        msg.contains("denied the request") || msg.to_lowercase().contains("admission"),
        "the rejection should come from the admission webhook, got: {msg}"
    );
    let _ = repls.delete(bad_repl, &DeleteParams::default()).await;

    // 7. The restore-only `inheritSecurityContextFrom: { snapshot: {} }` variant is
    //    DENIED on a SnapshotPolicy: a backup's identity is read from the live
    //    workload — it is the run that CREATES the recorded identity, it cannot
    //    consume one.
    let bad_snap_inherit = "webhook-deny-policy-snapshot-inherit";
    let _ = configs
        .delete(bad_snap_inherit, &DeleteParams::default())
        .await;
    let err = configs
        .create(
            &PostParams::default(),
            &backup_config_with_snapshot_inherit(bad_snap_inherit),
        )
        .await
        .expect_err("inheritSecurityContextFrom.snapshot on a SnapshotPolicy must be DENIED");
    let msg = err.to_string();
    assert!(
        msg.contains("denied the request") || msg.to_lowercase().contains("admission"),
        "the rejection should come from the admission webhook, got: {msg}"
    );
    assert!(
        msg.contains("restore-only"),
        "the denial must say the variant is restore-only, got: {msg}"
    );
    let _ = configs
        .delete(bad_snap_inherit, &DeleteParams::default())
        .await;

    // 8. The SAME variant on a Restore is ACCEPTED — with the declarative
    //    `fromPolicy` source (the recorded identity resolves via the controller's
    //    CR-catalog search, so admission has nothing to reject). This is the pair
    //    that proves the deployed webhook distinguishes the kinds.
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let ok_restore = "webhook-allow-restore-snapshot-inherit";
    let _ = restores.delete(ok_restore, &DeleteParams::default()).await;
    restores
        .create(
            &PostParams::default(),
            &restore_with_snapshot_inherit(ok_restore),
        )
        .await
        .expect("fromPolicy + inheritSecurityContextFrom.snapshot must be ADMITTED on a Restore");
    // Don't let it linger holding on MissingRecordedIdentity against absent infra.
    let _ = restores.delete(ok_restore, &DeleteParams::default()).await;
}

/// A `SnapshotPolicy` whose mover sets the restore-only `snapshot: {}` inherit —
/// structurally valid (the CRD schema carries the variant on every mover surface),
/// but semantically impossible on a backup: admission rejects it.
fn backup_config_with_snapshot_inherit(name: &str) -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "any" },
            "sources": [ { "pvc": { "name": "data" } } ],
            "retention": { "keepLatest": 5 },
            "mover": { "inheritSecurityContextFrom": { "snapshot": {} } }
        }
    }))
    .expect("SnapshotPolicy JSON deserializes")
}

/// A `Restore` inheriting the backup's RECORDED identity with the declarative
/// `fromPolicy` source — valid at admission with every source (Phase 3).
fn restore_with_snapshot_inherit(name: &str) -> Restore {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "source": { "fromPolicy": { "name": "any" } },
            "target": { "pvcRef": { "name": "any-target" } },
            "mover": { "inheritSecurityContextFrom": { "snapshot": {} } }
        }
    }))
    .expect("Restore JSON deserializes")
}

/// A `RepositoryReplication` whose mover sets `inheritSecurityContextFrom` — structurally
/// valid, but unhonorable: replication never reads workload files, so the reconciler would
/// silently drop it. Admission rejects it instead.
fn replication_with_inherit(name: &str) -> RepositoryReplication {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "RepositoryReplication",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "sourceRef": { "kind": "Repository", "name": "any" },
            "destination": { "s3": { "bucket": "mirror", "region": "us-east-1" } },
            "schedule": { "cron": "0 5 * * *" },
            "mover": {
                "inheritSecurityContextFrom": { "pvcConsumer": {} }
            }
        }
    }))
    .expect("RepositoryReplication JSON deserializes")
}

/// True when every webhook in the ValidatingWebhookConfiguration carries a
/// non-empty caBundle. Returns `kube::Error` so it composes with the
/// `wait_until` polling closures (whose error type is `kube::Error`).
async fn validating_has_ca_bundle(client: &Client) -> Result<bool, kube::Error> {
    let api: Api<ValidatingWebhookConfiguration> = Api::all(client.clone());
    let Some(cfg) = api.get_opt(VALIDATING_CONFIG).await? else {
        return Ok(false);
    };
    let webhooks = cfg.webhooks.unwrap_or_default();
    Ok(!webhooks.is_empty()
        && webhooks.iter().all(|w| {
            w.client_config
                .ca_bundle
                .as_ref()
                .is_some_and(|b| !b.0.is_empty())
        }))
}

/// True when every webhook in the MutatingWebhookConfiguration carries a
/// non-empty caBundle. Returns `kube::Error` (see [`validating_has_ca_bundle`]).
async fn mutating_has_ca_bundle(client: &Client) -> Result<bool, kube::Error> {
    let api: Api<MutatingWebhookConfiguration> = Api::all(client.clone());
    let Some(cfg) = api.get_opt(MUTATING_CONFIG).await? else {
        return Ok(false);
    };
    let webhooks = cfg.webhooks.unwrap_or_default();
    Ok(!webhooks.is_empty()
        && webhooks.iter().all(|w| {
            w.client_config
                .ca_bundle
                .as_ref()
                .is_some_and(|b| !b.0.is_empty())
        }))
}
