//! #829 at the controller boundary: the afterSnapshot gate makes NO API call
//! for a run that never owed hooks, and closes for good on an armed run whose
//! hooks vanished — never creating a hook Job in either case.

use std::sync::Mutex;

use http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use kube::client::Body;
use serde_json::{Value, json};

use super::*;
use crate::snapshot::hooks::{hook_plan_patch, pin_hook_plan_once, run_post_hooks_once};

/// One recorded request: `"METHOD /path"` and its JSON body (`Null` if none).
type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// A mock apiserver: a GET of the `SnapshotPolicy` answers `policy` (or 404
/// when `None`); every other request answers `200` with the Snapshot fixture.
fn recording_client(calls: Calls, snapshot: Value, policy: Option<Value>) -> kube::Client {
    let svc = tower::service_fn(move |req: Request<Body>| {
        let calls = calls.clone();
        let snapshot = snapshot.clone();
        let policy = policy.clone();
        async move {
            let line = format!("{} {}", req.method(), req.uri().path());
            let is_policy = line.contains("/snapshotpolicies/");
            let bytes = req.into_body().collect().await.expect("body").to_bytes();
            let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            calls.lock().unwrap().push((line, body));
            let (status, reply) = match (is_policy, policy) {
                (true, Some(p)) => (StatusCode::OK, p),
                (true, None) => (StatusCode::NOT_FOUND, kopiur_testkit::not_found_body()),
                (false, _) => (StatusCode::OK, snapshot),
            };
            let resp = Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&reply).unwrap()))
                .unwrap();
            Ok::<_, std::convert::Infallible>(resp)
        }
    });
    kube::Client::new(svc, "apps")
}

fn snapshot_json(phase: &str, hooks: Value) -> Value {
    json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Snapshot",
        "metadata": { "name": "old-run", "namespace": "apps", "uid": "u-1" },
        "spec": { "policyRef": { "name": "nightly" } },
        "status": { "phase": phase, "hooks": hooks },
    })
}

/// The reporter's policy: a scale-up `runJob` added as an `afterSnapshot` hook.
fn policy_json(after_hooks: bool) -> Value {
    let after = if after_hooks {
        json!([{ "runJob": { "jobSpec": { "template": { "spec": {
            "restartPolicy": "Never",
            "containers": [{ "name": "scale-up", "image": "bitnami/kubectl" }]
        }}}}}])
    } else {
        json!([])
    };
    json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotPolicy",
        "metadata": { "name": "nightly", "namespace": "apps" },
        "spec": {
            "repositoryRef": { "kind": "Repository", "name": "nas" },
            "hooks": { "afterSnapshot": after },
        },
    })
}

struct Harness {
    calls: Calls,
    ctx: Context,
    api: Api<Snapshot>,
    snapshot: Snapshot,
}

fn harness(phase: &str, hooks: Value, policy: Option<Value>) -> Harness {
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let snap = snapshot_json(phase, hooks);
    let client = recording_client(calls.clone(), snap.clone(), policy);
    Harness {
        calls,
        ctx: Context::test_context(client.clone()),
        api: Api::namespaced(client, "apps"),
        snapshot: serde_json::from_value(snap).expect("valid Snapshot fixture"),
    }
}

impl Harness {
    async fn run_post(&self) -> Option<(crate::hooks::HookFailure, String)> {
        run_post_hooks_once(&self.snapshot, &self.ctx, &self.api, "apps", "old-run")
            .await
            .expect("post-hook gate must not error")
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }

    fn status_patches(&self) -> Vec<Value> {
        self.calls()
            .into_iter()
            .filter(|(l, _)| l.starts_with("PATCH ") && l.ends_with("/old-run/status"))
            .map(|(_, b)| b)
            .collect()
    }

    fn assert_no_hook_job(&self) {
        let calls = self.calls();
        assert!(
            !calls.iter().any(|(l, _)| l.contains("/jobs")),
            "no hook Job may be created: {calls:?}"
        );
    }
}

#[tokio::test]
async fn issue_829_a_terminal_run_without_a_plan_never_runs_newly_added_hooks() {
    // The reported shape, verbatim: a Snapshot that reached `Failed` before its
    // policy had any hooks (no `status.hooks` at all), reconciled after the
    // policy gained a scale-up `afterSnapshot` runJob.
    for phase in ["Failed", "Succeeded"] {
        let h = harness(phase, Value::Null, Some(policy_json(true)));
        assert!(h.run_post().await.is_none());
        assert!(
            h.calls().is_empty(),
            "{phase}: the gate must decide from status alone, without even \
             reading the policy: {:?}",
            h.calls()
        );
    }
}

#[tokio::test]
async fn a_run_launched_without_after_hooks_stays_unowed() {
    // `NotArmed` + a beforeSnapshot stamp: the policy had only beforeSnapshot
    // hooks at launch, then gained afterSnapshot hooks.
    let h = harness(
        "Succeeded",
        json!({ "postPlan": "NotArmed", "preCompletedAt": "2026-12-04T09:00:00Z" }),
        Some(policy_json(true)),
    );
    assert!(h.run_post().await.is_none());
    assert!(h.calls().is_empty(), "{:?}", h.calls());
}

#[tokio::test]
async fn an_armed_run_whose_hooks_were_removed_closes_the_gate_and_warns() {
    let h = harness(
        "Failed",
        json!({ "postPlan": "Armed", "preCompletedAt": "2026-12-04T09:00:00Z" }),
        Some(policy_json(false)),
    );
    assert!(h.run_post().await.is_none());
    h.assert_no_hook_job();
    let patches = h.status_patches();
    assert_eq!(patches.len(), 1, "{:?}", h.calls());
    assert!(
        patches[0]
            .pointer("/status/hooks/postCompletedAt")
            .is_some(),
        "the gate must close so a re-added hook cannot fire later: {patches:?}"
    );
    assert!(
        h.calls().iter().any(|(l, b)| l.starts_with("POST ")
            && l.contains("/events")
            && b.to_string()
                .contains(crate::consts::POST_HOOKS_ABANDONED_REASON)),
        "a Warning Event must say the resume never ran: {:?}",
        h.calls()
    );
}

#[tokio::test]
async fn an_armed_run_whose_policy_is_gone_closes_the_gate() {
    let h = harness("Succeeded", json!({ "postPlan": "Armed" }), None);
    assert!(h.run_post().await.is_none());
    h.assert_no_hook_job();
    assert!(
        h.status_patches()
            .iter()
            .any(|p| p.pointer("/status/hooks/postCompletedAt").is_some()),
        "{:?}",
        h.calls()
    );
}

#[tokio::test]
async fn a_completed_gate_never_reads_the_policy_again() {
    let h = harness(
        "Succeeded",
        json!({ "postPlan": "Armed", "postCompletedAt": "2026-12-04T09:05:00Z" }),
        Some(policy_json(true)),
    );
    assert!(h.run_post().await.is_none());
    assert!(h.calls().is_empty(), "{:?}", h.calls());
}

#[tokio::test]
async fn launch_pins_the_plan_once_from_the_policy() {
    let policy: SnapshotPolicy = serde_json::from_value(policy_json(true)).unwrap();
    // Unpinned: one status patch carrying `postPlan: Armed`.
    let h = harness("Running", Value::Null, None);
    pin_hook_plan_once(&h.snapshot, &h.api, "old-run", &policy)
        .await
        .unwrap();
    let patches = h.status_patches();
    assert_eq!(patches.len(), 1, "{:?}", h.calls());
    assert_eq!(
        patches[0].pointer("/status/hooks/postPlan"),
        Some(&json!("Armed"))
    );
    assert!(
        patches[0].pointer("/status/hooks/preCompletedAt").is_some(),
        "an afterSnapshot-only policy closes the empty beforeSnapshot gate in the same patch"
    );

    // A hook-less policy pins `NotArmed` — the decision is recorded either way.
    let bare: SnapshotPolicy = serde_json::from_value(policy_json(false)).unwrap();
    let h = harness("Running", Value::Null, None);
    pin_hook_plan_once(&h.snapshot, &h.api, "old-run", &bare)
        .await
        .unwrap();
    assert_eq!(
        h.status_patches()[0].pointer("/status/hooks/postPlan"),
        Some(&json!("NotArmed"))
    );

    // Already pinned: a later launch pass never re-decides, whatever the policy says now.
    let h = harness("Running", json!({ "postPlan": "NotArmed" }), None);
    pin_hook_plan_once(&h.snapshot, &h.api, "old-run", &policy)
        .await
        .unwrap();
    assert!(h.calls().is_empty(), "{:?}", h.calls());
}

#[test]
fn the_abandoned_message_names_the_policy_and_the_remedy() {
    let edited = crate::snapshot::hooks::abandoned_post_hooks_message("nightly", true);
    assert!(edited.contains("nightly") && edited.contains("no longer has afterSnapshot hooks"));
    assert!(edited.contains("resume it by hand"), "{edited}");
    let gone = crate::snapshot::hooks::abandoned_post_hooks_message("nightly", false);
    assert!(gone.contains("no longer exists"), "{gone}");
}

/// Greptile on #838: a run can wait across launch passes (CSI staging) after
/// pinning its plan. If the policy gains a scale-down/resume pair during that
/// wait, the scale-down must NOT run on a later pass while the pinned plan skips
/// the resume. Pinning against a policy with no beforeSnapshot hooks therefore
/// closes that gate atomically, in the same patch as `postPlan`.
#[test]
fn a_hook_less_pin_closes_the_pre_hook_gate_in_the_same_patch() {
    use kopiur_api::snapshot::{HookExecutionStatus, PostHookPlan};
    use kopiur_api::snapshot_policy::Hooks;
    let now = "2026-12-05T10:00:00Z";
    for hooks in [None, Some(Hooks::default())] {
        let patch = hook_plan_patch(hooks.as_ref(), now);
        let pinned: HookExecutionStatus =
            serde_json::from_value(patch["hooks"].clone()).expect("a HookExecutionStatus");
        assert_eq!(pinned.post_plan, Some(PostHookPlan::NotArmed));
        assert_eq!(
            pinned.pre_completed_at.as_deref(),
            Some(now),
            "the beforeSnapshot gate must close with the pin: {patch}"
        );
    }
    // With beforeSnapshot hooks the gate stays open: they run on this pass and
    // stamp it themselves when they complete.
    let policy: SnapshotPolicy = serde_json::from_value(json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotPolicy",
        "metadata": { "name": "nightly", "namespace": "apps" },
        "spec": {
            "repositoryRef": { "kind": "Repository", "name": "nas" },
            "hooks": {
                "beforeSnapshot": [{ "httpRequest": { "url": "https://example.invalid/down" } }],
                "afterSnapshot": [{ "httpRequest": { "url": "https://example.invalid/up" } }]
            }
        }
    }))
    .unwrap();
    let patch = hook_plan_patch(policy.spec.hooks.as_ref(), now);
    assert_eq!(patch.pointer("/hooks/postPlan"), Some(&json!("Armed")));
    assert!(patch.pointer("/hooks/preCompletedAt").is_none(), "{patch}");
}
