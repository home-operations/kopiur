//! Mover permissions: cross-namespace RBAC minting and the privileged-mover opt-in.

use super::*;

/// Cross-namespace mover RBAC + credentials (ADR §4.12). A Snapshot in a workload
/// namespace SEPARATE from the operator's must (a) get a least-privilege
/// `kopiur-mover` ServiceAccount + RoleBinding MINTED in that namespace by the
/// controller, and (b) when its credentials Secret is absent there, surface a clear
/// `CredentialsAvailable=False` / `MissingCredentialsSecret` condition rather than
/// launching a Job that hangs. Adding the Secret clears the condition.
///
/// Before the fix the mover Job referenced an SA (and `envFrom` Secret) that only
/// existed in the operator namespace, so a cross-namespace Snapshot wedged in
/// `Running` with the Job stuck in `FailedCreate: serviceaccount ... not found` —
/// this test would time out waiting for the SA to appear.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn cross_namespace_backup_mints_mover_rbac_and_surfaces_missing_creds() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    // A workload namespace distinct from the operator's (E2E_NAMESPACE).
    const APP_NS: &str = "kopiur-e2e-app";
    // The chart-minted mover identity (release name `kopiur` → `kopiur-mover`).
    const MOVER_NAME: &str = "kopiur-mover";

    ensure_namespace(&client, APP_NS)
        .await
        .expect("create workload namespace");

    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), APP_NS);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), APP_NS);
    let sas: Api<ServiceAccount> = Api::namespaced(client.clone(), APP_NS);
    let rbs: Api<RoleBinding> = Api::namespaced(client.clone(), APP_NS);

    // 1. A ClusterRepository (its Secret lives in E2E_NAMESPACE) reaches Ready.
    crepos
        .create(
            &PostParams::default(),
            &cr(cluster_repository_json("e2e-xns-crepo")),
        )
        .await
        .expect("create ClusterRepository");
    wait_phase(&crepos, "e2e-xns-crepo", "Ready")
        .await
        .expect("ClusterRepository should reach Ready");

    // 2. SnapshotPolicy + Snapshot in the WORKLOAD namespace. No creds Secret there yet.
    let cfg = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "e2e-xns-cfg", "namespace": APP_NS },
        "spec": {
            "repository": { "kind": "ClusterRepository", "name": "e2e-xns-crepo" },
            "sources": [ { "pvc": { "name": "e2e-src" } } ],
            // e2e-src is a statically-provisioned (non-CSI) hostPath PVC; copyMethod
            // now defaults to Snapshot, which would fail preflight against it.
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 }
        }
    });
    configs
        .create(&PostParams::default(), &cr(cfg))
        .await
        .expect("create SnapshotPolicy in workload ns");
    backups
        .create(
            &PostParams::default(),
            &cr(backup_json_ns("e2e-xns-backup", "e2e-xns-cfg", APP_NS)),
        )
        .await
        .expect("create Snapshot in workload ns");

    // 3. The controller mints the mover SA + RoleBinding in the workload namespace
    //    (this is the core of the fix — it happens before the creds check).
    wait_until(
        &format!("ServiceAccount {APP_NS}/{MOVER_NAME} minted"),
        default_timeout(),
        poll_interval(),
        || async { sas.get_opt(MOVER_NAME).await.map(|o| o.map(|_| ())) },
    )
    .await
    .expect("mover ServiceAccount minted in workload namespace");
    let rb = wait_until(
        &format!("RoleBinding {APP_NS}/{MOVER_NAME} minted"),
        default_timeout(),
        poll_interval(),
        || async { rbs.get_opt(MOVER_NAME).await },
    )
    .await
    .expect("mover RoleBinding minted in workload namespace");
    assert_eq!(
        rb.role_ref.name, MOVER_NAME,
        "RoleBinding must target the mover role"
    );

    // 4. Missing creds → clear, actionable CredentialsAvailable=False condition.
    wait_condition(&backups, "e2e-xns-backup", "CredentialsAvailable", "False")
        .await
        .expect("Snapshot should report CredentialsAvailable=False when the Secret is absent");
    let s = status_json(&backups, "e2e-xns-backup").await;
    let cond = s
        .get("conditions")
        .and_then(|c| c.as_array())
        .and_then(|a| {
            a.iter()
                .find(|c| c.get("type").and_then(|t| t.as_str()) == Some("CredentialsAvailable"))
        })
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    assert_eq!(
        cond.get("reason").and_then(|r| r.as_str()),
        Some("MissingCredentialsSecret")
    );
    let msg = cond.get("message").and_then(|m| m.as_str()).unwrap_or("");
    assert!(
        msg.contains(CREDS_SECRET) && msg.contains(APP_NS) && msg.contains("envFrom"),
        "condition message must name the Secret, the namespace, and explain envFrom; got: {msg}"
    );

    // 5. Place the Secret in the workload namespace → the condition clears to True.
    apply_secret(
        &client,
        APP_NS,
        CREDS_SECRET,
        &[("KOPIA_PASSWORD", "e2e-test-password-123")],
    )
    .await
    .expect("apply creds Secret into workload namespace");
    wait_condition(&backups, "e2e-xns-backup", "CredentialsAvailable", "True")
        .await
        .expect("Snapshot CredentialsAvailable should clear once the Secret is present");

    // Cleanup: the cluster-scoped repo + the workload namespace (GCs its CRs).
    let _ = crepos
        .delete("e2e-xns-crepo", &DeleteParams::default())
        .await;
    let nss: Api<k8s_openapi::api::core::v1::Namespace> = Api::all(client.clone());
    let _ = nss.delete(APP_NS, &DeleteParams::default()).await;
}

/// Privileged-mover namespace opt-in (ADR §4.11/§G16). A `SnapshotPolicy` whose
/// `spec.mover.securityContext` runs as root must be REFUSED with a clear
/// `MoverPermitted=False` / `PrivilegedMoverNotPermitted` condition until the
/// workload namespace carries the `kopiur.home-operations.com/privileged-movers`
/// annotation — then it clears. Mirrors VolSync's privileged-movers gate: a tenant
/// could otherwise reuse the minted mover ServiceAccount to run root pods.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn privileged_mover_requires_namespace_optin() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    const APP_NS: &str = "kopiur-e2e-priv";

    ensure_namespace(&client, APP_NS)
        .await
        .expect("create workload namespace");
    // Creds present in the workload ns so the run reaches the privileged-mover gate
    // (not the credentials gate).
    apply_secret(
        &client,
        APP_NS,
        CREDS_SECRET,
        &[("KOPIA_PASSWORD", "e2e-test-password-123")],
    )
    .await
    .expect("apply creds Secret");

    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), APP_NS);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), APP_NS);

    crepos
        .create(
            &PostParams::default(),
            &cr(cluster_repository_json("e2e-priv-crepo")),
        )
        .await
        .expect("create ClusterRepository");
    wait_phase(&crepos, "e2e-priv-crepo", "Ready")
        .await
        .expect("ClusterRepository should reach Ready");

    // A SnapshotPolicy whose mover runs as root (the trilium-rain shape).
    let cfg = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "e2e-priv-cfg", "namespace": APP_NS },
        "spec": {
            "repository": { "kind": "ClusterRepository", "name": "e2e-priv-crepo" },
            "sources": [ { "pvc": { "name": "e2e-src" } } ],
            // e2e-src is a statically-provisioned (non-CSI) hostPath PVC; copyMethod
            // now defaults to Snapshot, which would fail preflight against it.
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 },
            "mover": { "securityContext": { "runAsUser": 0, "runAsGroup": 0 } }
        }
    });
    configs
        .create(&PostParams::default(), &cr(cfg))
        .await
        .expect("create privileged SnapshotPolicy");
    backups
        .create(
            &PostParams::default(),
            &cr(backup_json_ns("e2e-priv-backup", "e2e-priv-cfg", APP_NS)),
        )
        .await
        .expect("create Snapshot");

    // Refused: MoverPermitted=False with the privileged-mover reason + opt-in hint.
    wait_condition(&backups, "e2e-priv-backup", "MoverPermitted", "False")
        .await
        .expect("privileged mover must be refused until the namespace opts in");
    let s = status_json(&backups, "e2e-priv-backup").await;
    let cond = s
        .get("conditions")
        .and_then(|c| c.as_array())
        .and_then(|a| {
            a.iter()
                .find(|c| c.get("type").and_then(|t| t.as_str()) == Some("MoverPermitted"))
        })
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    assert_eq!(
        cond.get("reason").and_then(|r| r.as_str()),
        Some("PrivilegedMoverNotPermitted")
    );
    assert!(
        cond.get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("")
            .contains("kopiur.home-operations.com/privileged-movers"),
        "message must tell the admin which annotation to set"
    );

    // Opt in → the gate clears. The deadline is deliberately BELOW the 300s
    // structural-backstop requeue: the blocked Snapshot only re-checks that
    // fast because the Namespace watch (`watch::namespace_to_snapshots`)
    // delivers the annotation — this used to be a 30s blind hot-loop instead.
    // (Deliberate trade: a dropped Namespace watch event — the CI black-hole
    // flake class — fails this test rather than hiding behind the backstop;
    // a failure here means watch delivery, not the gate, regressed.)
    annotate_namespace(
        &client,
        APP_NS,
        "kopiur.home-operations.com/privileged-movers",
        "true",
    )
    .await
    .expect("annotate namespace for privileged movers");
    if let Err(e) = wait_until(
        "e2e-priv-backup MoverPermitted=True (watch-delivered, beats the 300s backstop)",
        Duration::from_secs(240),
        poll_interval(),
        || async {
            let s = status_json(&backups, "e2e-priv-backup").await;
            Ok((condition_status(&s, "MoverPermitted").as_deref() == Some("True")).then_some(()))
        },
    )
    .await
    {
        // #194: leave evidence. A still-`Pending` object with the refusal means the
        // wake-up was lost; a `Running`/terminal one still carrying `False` means
        // the pre-launch clear was skipped and never revisited.
        let s = status_json(&backups, "e2e-priv-backup").await;
        panic!(
            "the namespace opt-in must un-stick the Snapshot via the Namespace watch: {e:#}\n\
             final status.phase={}\nfinal status.conditions={}",
            s.get("phase").unwrap_or(&serde_json::Value::Null),
            serde_json::to_string_pretty(s.get("conditions").unwrap_or(&serde_json::Value::Null))
                .unwrap_or_default(),
        );
    }

    // Cleanup.
    let _ = crepos
        .delete("e2e-priv-crepo", &DeleteParams::default())
        .await;
    let nss: Api<k8s_openapi::api::core::v1::Namespace> = Api::all(client.clone());
    let _ = nss.delete(APP_NS, &DeleteParams::default()).await;
}

/// A `Snapshot` JSON in an explicit namespace (cross-namespace scenarios).
fn backup_json_ns(name: &str, config: &str, ns: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": name, "namespace": ns },
        "spec": { "policyRef": { "name": config }, "deletionPolicy": "Retain" }
    })
}
