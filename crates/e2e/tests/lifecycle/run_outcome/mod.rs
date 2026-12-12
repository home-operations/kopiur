//! Run-outcome readiness (#871): `LastRunSucceeded` on every parent, and the
//! opt-in `spec.readiness.mode: RunOutcome` that folds a failed latest run into
//! kstatus `Ready` (`Ready=False`, `Stalled=True`, reason `LastRunFailed`).
//!
//! The failure is deterministic and cheap: a `beforeSnapshot` `workloadExec`
//! hook running `sh -c "exit 1"` aborts the `Snapshot` (`Failed`) before any
//! mover Job is created. Removing the hook and running again is the fix.
//!
//! One file per parent: `policy.rs` (the `SnapshotPolicy` per-cell fold) and
//! `schedule.rs` (the `SnapshotSchedule` slot streak). The helpers below are
//! shared, so a further scenario (e.g. `spec.trigger.manual`) slots in as its
//! own file without touching these.

use super::*;

use k8s_openapi::api::core::v1::Pod;
use kopiur_e2e::builders;
use kopiur_e2e::common::{find_condition, snapshot_json};

mod policy;
mod schedule;

/// The shared filesystem `Repository` the lifecycle scenarios back up into.
const REPO: &str = "e2e-repo";
/// The pod the failing hook execs into (one per cluster, shared by every
/// scenario here — it only ever runs `exit 1`).
const HOOK_POD: &str = "e2e-runout-wl";
/// The `app` label [`HOOK_POD`] carries and the hook's `podSelector` matches.
const HOOK_APP: &str = "e2e-runout-wl";

/// A per-attempt suffix, so a nextest retry against the same cluster never
/// reads the previous attempt's recorded outcome off a reused name.
fn run_suffix() -> String {
    format!("{}", chrono::Utc::now().timestamp() % 1_000_000)
}

/// The shared `e2e-repo` Repository, Ready, plus the Running pod the failing
/// hook execs into.
async fn ensure_run_outcome_world(client: &Client) {
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = repos
        .create(&PostParams::default(), &cr(repository_json(REPO)))
        .await;
    wait_phase(&repos, REPO, "Ready")
        .await
        .expect("e2e-repo should reach Ready");

    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    if pods.get_opt(HOOK_POD).await.ok().flatten().is_none() {
        let pod = builders::sleeper_pod(
            E2E_NAMESPACE,
            HOOK_POD,
            &[("app", HOOK_APP)],
            "e2e-src",
            "/data",
        );
        let _ = pods.create(&PostParams::default(), &pod).await;
    }
    wait_until(
        "run-outcome hook pod Running",
        default_timeout(),
        poll_interval(),
        || async {
            let p = pods.get_opt(HOOK_POD).await?;
            Ok(p.and_then(|p| p.status)
                .and_then(|s| s.phase)
                .filter(|ph| ph == "Running"))
        },
    )
    .await
    .expect("the hook workload pod should be Running");
}

/// `spec.hooks` with one `beforeSnapshot` hook that always fails and aborts the
/// run (`continueOnFailure: false`): every Snapshot of the policy ends `Failed`.
fn failing_hook() -> serde_json::Value {
    serde_json::json!({ "beforeSnapshot": [ { "workloadExec": {
        "podSelector": { "matchLabels": { "app": HOOK_APP } },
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
