//! `SnapshotPolicy.spec.trigger.manual` — the GitOps trigger — under
//! `readiness.mode: RunOutcome`: a token holds `Ready` until its run succeeds,
//! a new token mints a new run, a failed token stalls and is never re-run, and
//! the trigger children carry no ownerReference: a foreground policy delete
//! removes them only through the operator's stamped `Retain` cascade, never
//! by garbage collection.

use std::sync::Mutex;

use kopiur_api::consts::{PRUNED_BY_ANNOTATION, TRIGGER_TOKEN_ANNOTATION};

use super::*;

/// Merge-patch `spec` fields onto `policy`, returning the new generation.
async fn patch_spec(api: &Api<SnapshotPolicy>, policy: &str, spec: serde_json::Value) -> i64 {
    api.patch(
        policy,
        &PatchParams::default(),
        &Patch::Merge(serde_json::json!({ "spec": spec })),
    )
    .await
    .unwrap_or_else(|e| panic!("patch {policy} spec: {e}"))
    .metadata
    .generation
    .expect("a CR carries metadata.generation")
}

/// Set `spec.trigger.manual = token` and wait for the token's run to reach a
/// terminal `status.trigger.phase` (`Succeeded`/`Failed`). Returns that status
/// and whether an in-flight status (`Pending`/`Running`) was seen on the way.
///
/// Every in-flight status observed is checked on the spot: under
/// `RunOutcome` it must read `Ready=False` with
/// `Reconciling=True/TriggeredRunInProgress`. A run fast enough to never be
/// observed in flight skips that check rather than flaking.
async fn run_token(
    api: &Api<SnapshotPolicy>,
    policy: &str,
    token: &str,
    extra_spec: serde_json::Value,
) -> (serde_json::Value, bool) {
    let mut spec = extra_spec;
    spec["trigger"] = serde_json::json!({ "manual": token });
    patch_spec(api, policy, spec).await;
    let seen_in_flight = Mutex::new(false);
    let seen = &seen_in_flight;
    let s = wait_status(api, policy, &format!("trigger {token} terminal"), |s| {
        let t = &s["trigger"];
        if t["manual"] != token {
            return false;
        }
        match t["phase"].as_str() {
            Some("Succeeded" | "Failed") => true,
            Some("Pending" | "Running") => {
                let (ready, _) = cond_pair(s, "Ready");
                assert!(
                    ready == "False" && has(s, "Reconciling", "True", "TriggeredRunInProgress"),
                    "an in-flight trigger must hold Ready=False with \
                     Reconciling=True/TriggeredRunInProgress; got {s}"
                );
                *seen.lock().expect("lock") = true;
                false
            }
            _ => false,
        }
    })
    .await;
    let in_flight = *seen_in_flight.lock().expect("lock");
    (s, in_flight)
}

/// The single child of a single-cell token: `status.trigger.snapshots[0]`,
/// after checking the manifest has exactly one entry and its name shape.
fn only_trigger_child(s: &serde_json::Value, policy: &str) -> String {
    let manifest = s["trigger"]["snapshots"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(manifest.len(), 1, "one cell -> one trigger child; got {s}");
    let name = manifest[0].as_str().unwrap_or_default().to_string();
    assert!(
        name.starts_with(&format!("{policy}-trigger-")),
        "trigger child is named <policy>-trigger-<h8>; got {name}"
    );
    name
}

/// A succeeded trigger child: real kopia snapshot, the token annotation (full
/// sha256 hex, whose first 8 chars are the name's hash segment), and NO
/// ownerReferences.
async fn assert_trigger_child_ok(snapshots: &Api<Snapshot>, name: &str) {
    wait_phase(snapshots, name, "Succeeded")
        .await
        .unwrap_or_else(|e| panic!("trigger child {name} Succeeded: {e}"));
    let child = snapshots.get(name).await.expect("get trigger child");
    let status = serde_json::to_value(&child.status).unwrap_or_default();
    let id = status
        .pointer("/snapshot/kopiaSnapshotID")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        !id.is_empty(),
        "trigger child {name} must be a real kopia snapshot: {status}"
    );
    let token_hash = child
        .annotations()
        .get(TRIGGER_TOKEN_ANNOTATION)
        .cloned()
        .unwrap_or_else(|| panic!("trigger child {name} must carry {TRIGGER_TOKEN_ANNOTATION}"));
    assert!(
        token_hash.len() == 64 && name.ends_with(&token_hash[..8]),
        "the token annotation is the full sha256 hex, its first 8 chars the name's \
         hash segment; got {token_hash} on {name}"
    );
    assert!(
        child.owner_references().is_empty(),
        "a trigger child must carry NO ownerReference (GC would delete it unstamped on a \
         foreground policy delete); got {:?}",
        child.owner_references()
    );
}

/// Brief scenario 3: v1 runs and gates Ready until it succeeds; v2 mints a new
/// child; v3 with a failing hook stalls `TriggeredRunFailed` and its deleted
/// child is never re-minted; a foreground policy delete removes the succeeded
/// trigger children only through the stamped `Retain` cascade.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn manual_trigger_holds_until_success() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    Scenario::run(world.client().clone(), "trig", trigger_body).await;
}

async fn trigger_body(sc: Scenario) {
    let policies: Api<SnapshotPolicy> = Api::namespaced(sc.client.clone(), E2E_NAMESPACE);
    let snapshots: Api<Snapshot> = Api::namespaced(sc.client.clone(), E2E_NAMESPACE);
    let policy = sc.name("cfg");
    create_policy(
        &policies,
        &policy,
        serde_json::json!({ "readiness": { "mode": "RunOutcome" } }),
    )
    .await;
    wait_status(&policies, &policy, "Ready=True before any token", |s| {
        cond_pair(s, "Ready").0 == "True"
    })
    .await;

    // v1: the token's run holds Ready until it succeeds.
    let (s, in_flight) = run_token(&policies, &policy, "v1", serde_json::json!({})).await;
    eprintln!("[trigger] v1 observed in flight: {in_flight}");
    assert_eq!(s["trigger"]["phase"], "Succeeded", "v1 run: {s}");
    let v1 = only_trigger_child(&s, &policy);
    assert_eq!(
        s["trigger"]["children"][&v1], "Succeeded",
        "v1 children: {s}"
    );
    assert_trigger_child_ok(&snapshots, &v1).await;
    let s = wait_status(&policies, &policy, "Ready=True after v1", |s| {
        cond_pair(s, "Ready").0 == "True" && s["trigger"]["manual"] == "v1"
    })
    .await;
    assert_ne!(cond_pair(&s, "Stalled").0, "True", "no stall after v1: {s}");

    // v2: a NEW token mints a NEW child.
    let (s, in_flight) = run_token(&policies, &policy, "v2", serde_json::json!({})).await;
    eprintln!("[trigger] v2 observed in flight: {in_flight}");
    assert_eq!(s["trigger"]["phase"], "Succeeded", "v2 run: {s}");
    let v2 = only_trigger_child(&s, &policy);
    assert_ne!(v2, v1, "a new token must mint a new child");
    assert_eq!(
        s["trigger"]["children"][&v2], "Succeeded",
        "v2 children: {s}"
    );
    assert_trigger_child_ok(&snapshots, &v2).await;

    // v3 + a failing pre-hook: the token fails and stalls.
    let hook = serde_json::json!({ "hooks": sc.failing_hook() });
    let (_, _) = run_token(&policies, &policy, "v3", hook).await;
    let s = wait_status(&policies, &policy, "Stalled=True/TriggeredRunFailed", |s| {
        has(s, "Stalled", "True", "TriggeredRunFailed")
    })
    .await;
    assert_eq!(s["trigger"]["phase"], "Failed", "v3 run: {s}");
    assert_eq!(
        cond_pair(&s, "Ready").0,
        "False",
        "v3 holds Ready=False: {s}"
    );
    let v3 = only_trigger_child(&s, &policy);
    assert_eq!(s["trigger"]["children"][&v3], "Failed", "v3 children: {s}");

    // At most once: delete the failed child; it must NOT be re-minted. The
    // witness is a full reconcile after the delete (generation bump ->
    // observedGeneration), not a sleep.
    snapshots
        .delete(&v3, &DeleteParams::default())
        .await
        .expect("delete the failed trigger child");
    wait_until(
        &format!("failed trigger child {v3} gone"),
        default_timeout(),
        poll_interval(),
        || async { Ok(snapshots.get_opt(&v3).await?.is_none().then_some(())) },
    )
    .await
    .expect("the failed trigger child should be deleted");
    let generation = patch_spec(
        &policies,
        &policy,
        serde_json::json!({ "retention": { "keepLatest": 6 } }),
    )
    .await;
    let s = wait_status(
        &policies,
        &policy,
        &format!("observedGeneration == {generation}"),
        |s| s["observedGeneration"].as_i64() == Some(generation),
    )
    .await;
    assert!(
        snapshots.get_opt(&v3).await.expect("get v3").is_none(),
        "a failed token's child must never be re-minted (at most once per token)"
    );
    assert_eq!(s["trigger"]["phase"], "Failed", "v3 stays Failed: {s}");
    assert!(
        has(&s, "Stalled", "True", "TriggeredRunFailed"),
        "the failed token keeps the policy Stalled until the token changes: {s}"
    );

    // No-ownerRef regression guard, end to end. A FOREGROUND policy delete
    // (Argo CD's default prune) hands every ownerRef'd dependent to garbage
    // collection, which deletes it UNSTAMPED — its finalizer would then delete
    // the kopia snapshot under the produced `Delete` default. Without an
    // ownerRef, the only thing that removes a trigger child is the operator's
    // own `onPolicyDelete: Retain` cascade, which STAMPS `pruned-by:
    // policy-cascade` first (routing the finalizer to retain the kopia
    // snapshot). Hold the succeeded children with a test finalizer so the
    // stamp can be read once the policy is gone.
    for child in [&v1, &v2] {
        hold(&snapshots, child).await;
    }
    policies
        .delete(&policy, &DeleteParams::foreground())
        .await
        .expect("foreground-delete the policy");
    wait_until(
        &format!("policy {policy} gone"),
        default_timeout(),
        poll_interval(),
        || async { Ok(policies.get_opt(&policy).await?.is_none().then_some(())) },
    )
    .await
    .expect("the policy should finish its foreground deletion");
    for child in [&v1, &v2] {
        let snap = snapshots
            .get_opt(child)
            .await
            .expect("get trigger child")
            .unwrap_or_else(|| panic!("held trigger child {child} vanished"));
        assert!(
            snap.metadata.deletion_timestamp.is_some(),
            "the policy's Retain cascade deletes its trigger child {child}"
        );
        assert_eq!(
            snap.annotations()
                .get(PRUNED_BY_ANNOTATION)
                .map(String::as_str),
            Some("policy-cascade"),
            "trigger child {child} must be removed by the operator's stamped Retain cascade \
             (kopia snapshot kept), never by an unstamped GC delete; annotations: {:?}",
            snap.annotations()
        );
        super::cleanup::release_hold(&snapshots, child).await;
    }
}

/// Add [`HOLD_FINALIZER`] to `name`, keeping its existing finalizers (merge
/// patch replaces the array, so it is re-sent whole under the read
/// `resourceVersion`).
async fn hold(api: &Api<Snapshot>, name: &str) {
    let obj = api.get(name).await.expect("get Snapshot to hold");
    let mut finalizers = obj.metadata.finalizers.clone().unwrap_or_default();
    finalizers.push(HOLD_FINALIZER.to_string());
    api.patch(
        name,
        &PatchParams::default(),
        &Patch::Merge(serde_json::json!({ "metadata": {
            "finalizers": finalizers,
            "resourceVersion": obj.metadata.resource_version,
        } })),
    )
    .await
    .unwrap_or_else(|e| panic!("hold {name} with {HOLD_FINALIZER}: {e}"));
}
