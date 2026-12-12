//! Run-outcome readiness (#871): `LastRunSucceeded` on every parent, and the
//! opt-in `spec.readiness.mode: RunOutcome` that folds a failed latest run into
//! kstatus `Ready` (`Ready=False`, `Stalled=True`, reason `LastRunFailed`).
//!
//! The failure is deterministic and cheap: a `beforeSnapshot` `workloadExec`
//! hook running `sh -c "exit 1"` aborts the `Snapshot` (`Failed`) before any
//! mover Job is created. Removing the hook and running again is the fix.
//!
//! One file per surface: `policy.rs` (the `SnapshotPolicy` per-cell fold),
//! `schedule.rs` (the `SnapshotSchedule` slot streak) and `trigger.rs` (the
//! `spec.trigger.manual` GitOps trigger), sharing the helpers below. Every
//! scenario runs inside
//! `cleanup::Scenario::run`, which gives it its own volume-less hook pod and
//! deletes everything it created, on pass or panic.

use super::*;

use k8s_openapi::api::core::v1::Pod;
use kopiur_e2e::common::{find_condition, snapshot_json};

mod cleanup;
mod policy;
mod schedule;
mod trigger;
mod trigger_cascade;

use cleanup::Scenario;

/// The shared filesystem `Repository` the lifecycle scenarios back up into.
const REPO: &str = "e2e-repo";
/// A test-owned finalizer that holds an object in `Terminating` so the test
/// can read what the operator stamped on it before it disappears. Always
/// released by the test, and by the purge if the test panicked first.
const HOLD_FINALIZER: &str = "e2e.kopiur.home-operations.com/hold";

/// A per-attempt suffix, so a nextest retry against the same cluster never
/// reads the previous attempt's recorded outcome off a reused name.
fn run_suffix() -> String {
    format!("{}", chrono::Utc::now().timestamp() % 1_000_000)
}

/// The scenario's own hook pod: busybox `sleep`, NO volume. It must not mount
/// any PVC — a pod mounting the shared `e2e-src` is a consumer of that claim
/// to the operator's compat/pvcConsumer resolution and would leak into the
/// other lifecycle scenarios. Labelled `app=<name>`, which the failing hook's
/// `podSelector` matches.
fn hook_pod(name: &str) -> Pod {
    cr(serde_json::json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE, "labels": { "app": name } },
        "spec": {
            "restartPolicy": "Never",
            "terminationGracePeriodSeconds": 0,
            "containers": [{
                "name": "app",
                "image": kopiur_e2e::consts::BUSYBOX_IMAGE,
                "imagePullPolicy": "IfNotPresent",
                "command": ["sleep", "3600"]
            }]
        }
    }))
}

/// The shared `e2e-repo` Repository, Ready, plus the scenario's own Running
/// hook pod `pod` (created fresh: [`Scenario::run`] deleted any leftover).
async fn ensure_run_outcome_world(client: &Client, pod: &str) {
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = repos
        .create(&PostParams::default(), &cr(repository_json(REPO)))
        .await;
    wait_phase(&repos, REPO, "Ready")
        .await
        .expect("e2e-repo should reach Ready");

    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    pods.create(&PostParams::default(), &hook_pod(pod))
        .await
        .unwrap_or_else(|e| panic!("create hook pod {pod}: {e}"));
    wait_until(
        &format!("hook pod {pod} Running"),
        default_timeout(),
        poll_interval(),
        || async {
            let p = pods.get_opt(pod).await?;
            Ok(p.and_then(|p| p.status)
                .and_then(|s| s.phase)
                .filter(|ph| ph == "Running"))
        },
    )
    .await
    .expect("the hook workload pod should be Running");
}

/// `spec.hooks` with one `beforeSnapshot` hook, exec'd into the pod labelled
/// `app=<pod>`, that always fails and aborts the run (`continueOnFailure:
/// false`): every Snapshot of the policy ends `Failed`, with no mover Job.
fn failing_hook(pod: &str) -> serde_json::Value {
    serde_json::json!({ "beforeSnapshot": [ { "workloadExec": {
        "podSelector": { "matchLabels": { "app": pod } },
        "command": ["sh", "-c", "exit 1"],
        "timeout": "1m",
        "continueOnFailure": false
    } } ] })
}

/// Create a `SnapshotPolicy` over `e2e-src` in `e2e-repo` with `extra` spec
/// fields merged in (bare spec fields — see `merge_spec`).
async fn create_policy(api: &Api<SnapshotPolicy>, name: &str, extra: serde_json::Value) {
    api.create(
        &PostParams::default(),
        &cr(snapshot_policy_json(
            E2E_NAMESPACE,
            name,
            "Repository",
            REPO,
            extra,
        )),
    )
    .await
    .unwrap_or_else(|e| panic!("create SnapshotPolicy {name}: {e}"));
}

/// Mint a manual `Snapshot` of `policy` (carrying the policy's config label, so
/// it is one of the policy's counted children) and wait for `want_phase`.
async fn run_once(api: &Api<Snapshot>, name: &str, policy: &str, want_phase: &str) {
    api.create(
        &PostParams::default(),
        &cr(snapshot_json(
            E2E_NAMESPACE,
            name,
            policy,
            serde_json::json!({}),
        )),
    )
    .await
    .unwrap_or_else(|e| panic!("create Snapshot {name}: {e}"));
    wait_phase(api, name, want_phase)
        .await
        .unwrap_or_else(|e| panic!("Snapshot {name} should reach {want_phase}: {e}"));
}

/// `(status, reason)` of `status.conditions[type=type_]`, `None` when absent.
fn cond(status: &serde_json::Value, type_: &str) -> Option<(String, String)> {
    let c = find_condition(status, type_)?;
    let field = |f: &str| c.get(f).and_then(|v| v.as_str()).unwrap_or("").to_string();
    Some((field("status"), field("reason")))
}

/// `cond` as `(&str, &str)` for terse assertions; `("", "")` when absent.
fn cond_pair(status: &serde_json::Value, type_: &str) -> (String, String) {
    cond(status, type_).unwrap_or_default()
}

/// Poll `name`'s status until `pred` holds, returning that status.
async fn wait_status<K, P>(api: &Api<K>, name: &str, what: &str, pred: P) -> serde_json::Value
where
    K: kube::Resource + Clone + serde::de::DeserializeOwned + serde::Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
    P: Fn(&serde_json::Value) -> bool,
{
    let pred = &pred;
    wait_until(
        &format!("{name}: {what}"),
        default_timeout(),
        poll_interval(),
        || async move {
            let s = status_json(api, name).await;
            Ok(pred(&s).then_some(s))
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{name}: {what}: {e}"))
}

/// Whether `status` carries `type_` with exactly this `(status, reason)`.
fn has(status: &serde_json::Value, type_: &str, want: &str, reason: &str) -> bool {
    cond(status, type_).is_some_and(|(s, r)| s == want && r == reason)
}
