//! `SnapshotPolicy.spec.trigger.manual` — the GitOps trigger — under
//! `readiness.mode: RunOutcome`: a token holds `Ready` until its run succeeds,
//! a new token mints a new run, a failed token stalls and is never re-run, and
//! the trigger children carry no ownerReference: a foreground policy delete
//! removes them only through the operator's stamped `Retain` cascade, never
//! by garbage collection.

use std::sync::Mutex;

use kopiur_api::consts::TRIGGER_TOKEN_ANNOTATION;

use super::trigger_cascade::cascade_keeps_kopia_snapshots;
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
/// ownerReferences. Returns the child's kopia snapshot id.
async fn assert_trigger_child_ok(snapshots: &Api<Snapshot>, name: &str) -> String {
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
    id.to_string()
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
    let v1 = succeeded_token(&policies, &snapshots, &policy, "v1").await;
    let s = wait_status(&policies, &policy, "Ready=True after v1", |s| {
        cond_pair(s, "Ready").0 == "True" && s["trigger"]["manual"] == "v1"
    })
    .await;
    assert_ne!(cond_pair(&s, "Stalled").0, "True", "no stall after v1: {s}");

    // v2: a NEW token mints a NEW child.
    let v2 = succeeded_token(&policies, &snapshots, &policy, "v2").await;
    assert_ne!(v2.0, v1.0, "a new token must mint a new child");

    // v3 + a failing pre-hook: the token fails, stalls, and is never re-run.
    let v3 = failed_token(&policies, &policy, sc.failing_hook()).await;
    assert_not_reminted(&policies, &snapshots, &policy, &v3).await;

    cascade_keeps_kopia_snapshots(&sc.client, &policy, &[v1, v2]).await;
}

/// Run `token` to `Succeeded` and check its one child end to end. Returns the
/// child's `(name, kopiaSnapshotID)`.
async fn succeeded_token(
    policies: &Api<SnapshotPolicy>,
    snapshots: &Api<Snapshot>,
    policy: &str,
    token: &str,
) -> (String, String) {
    let (s, in_flight) = run_token(policies, policy, token, serde_json::json!({})).await;
    eprintln!("[trigger] {token} observed in flight: {in_flight}");
    assert_eq!(s["trigger"]["phase"], "Succeeded", "{token} run: {s}");
    let child = only_trigger_child(&s, policy);
    assert_eq!(
        s["trigger"]["children"][&child], "Succeeded",
        "{token} children: {s}"
    );
    let id = assert_trigger_child_ok(snapshots, &child).await;
    (child, id)
}

/// Run token `v3` with `hook` (the failing pre-hook) merged in: the token
/// fails, `Ready=False`, `Stalled=True/TriggeredRunFailed`. Returns the failed
/// child's name.
async fn failed_token(
    policies: &Api<SnapshotPolicy>,
    policy: &str,
    hook: serde_json::Value,
) -> String {
    run_token(policies, policy, "v3", serde_json::json!({ "hooks": hook })).await;
    let s = wait_status(policies, policy, "Stalled=True/TriggeredRunFailed", |s| {
        has(s, "Stalled", "True", "TriggeredRunFailed")
    })
    .await;
    assert_eq!(s["trigger"]["phase"], "Failed", "v3 run: {s}");
    assert_eq!(
        cond_pair(&s, "Ready").0,
        "False",
        "v3 holds Ready=False: {s}"
    );
    let child = only_trigger_child(&s, policy);
    assert_eq!(
        s["trigger"]["children"][&child], "Failed",
        "v3 children: {s}"
    );
    child
}

/// At most once: delete the failed child; it must NOT be re-minted. The
/// witness is a full reconcile after the delete (generation bump ->
/// observedGeneration), not a sleep.
async fn assert_not_reminted(
    policies: &Api<SnapshotPolicy>,
    snapshots: &Api<Snapshot>,
    policy: &str,
    child: &str,
) {
    snapshots
        .delete(child, &DeleteParams::default())
        .await
        .expect("delete the failed trigger child");
    wait_gone(snapshots, child).await;
    let generation = patch_spec(
        policies,
        policy,
        serde_json::json!({ "retention": { "keepLatest": 6 } }),
    )
    .await;
    let s = wait_status(
        policies,
        policy,
        &format!("observedGeneration == {generation}"),
        |s| s["observedGeneration"].as_i64() == Some(generation),
    )
    .await;
    assert!(
        snapshots.get_opt(child).await.expect("get v3").is_none(),
        "a failed token's child must never be re-minted (at most once per token)"
    );
    assert_eq!(s["trigger"]["phase"], "Failed", "v3 stays Failed: {s}");
    assert!(
        has(&s, "Stalled", "True", "TriggeredRunFailed"),
        "the failed token keeps the policy Stalled until the token changes: {s}"
    );
}

/// Wait until the Snapshot `name` is gone.
pub(super) async fn wait_gone(snapshots: &Api<Snapshot>, name: &str) {
    wait_until(
        &format!("Snapshot {name} gone"),
        default_timeout(),
        poll_interval(),
        || async { Ok(snapshots.get_opt(name).await?.is_none().then_some(())) },
    )
    .await
    .unwrap_or_else(|e| panic!("Snapshot {name} should be deleted: {e}"));
}
