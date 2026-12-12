//! Panic-safe scenario scaffolding: every run-outcome scenario runs inside
//! [`Scenario::run`], which removes everything it created — Schedules,
//! Snapshots, Policies and the hook pod — whether the body passes or panics.
//!
//! Async cleanup cannot run in `Drop` (the test's current-thread runtime is
//! unwinding and blocking it would deadlock the client), so the body runs as
//! a spawned task: a panic surfaces as a `JoinError`, cleanup is awaited, and
//! the panic is then resumed so the test still fails with its own message.

use super::*;

use kube::api::ListParams;

/// Every object a run-outcome scenario creates is named under this prefix,
/// which is what [`purge_run_outcome_objects`] matches on.
const PREFIX: &str = "e2e-runout-";

/// One scenario's names. All derive from `prefix` so cleanup finds them.
#[derive(Clone)]
pub(crate) struct Scenario {
    pub(crate) client: Client,
    prefix: String,
}

impl Scenario {
    /// `<prefix>-<what>`: a policy, schedule or Snapshot name of this scenario.
    pub(crate) fn name(&self, what: &str) -> String {
        format!("{}-{what}", self.prefix)
    }

    /// This scenario's own hook pod (no volume; see [`hook_pod`]).
    pub(crate) fn pod(&self) -> String {
        self.name("wl")
    }

    /// The failing hook, aimed at this scenario's own pod.
    pub(crate) fn failing_hook(&self) -> serde_json::Value {
        failing_hook(&self.pod())
    }

    /// Run `body` with a fresh world, then clean up on pass AND on panic.
    ///
    /// Leftovers from an earlier aborted attempt are purged first, so a
    /// reused cluster starts clean too.
    pub(crate) async fn run<F, Fut>(client: Client, tag: &str, body: F)
    where
        F: FnOnce(Scenario) -> Fut,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let sc = Scenario {
            client,
            prefix: format!("{PREFIX}{tag}-{}", run_suffix()),
        };
        if let Err(e) = purge_run_outcome_objects(&sc.client).await {
            panic!("purge leftovers before scenario {}: {e}", sc.prefix);
        }
        ensure_run_outcome_world(&sc.client, &sc.pod()).await;
        let outcome = tokio::spawn(body(sc.clone())).await;
        let purged = purge_run_outcome_objects(&sc.client).await;
        // A failed body's panic is the finding: a cleanup failure after it is
        // only logged, never allowed to replace it.
        match (outcome, purged) {
            (Ok(()), Ok(())) => {}
            (Ok(()), Err(e)) => panic!("cleanup after scenario {}: {e}", sc.prefix),
            (Err(e), purged) => {
                if let Err(pe) = purged {
                    eprintln!(
                        "[run_outcome] cleanup after FAILED scenario {} also failed: {pe}",
                        sc.prefix
                    );
                }
                match e.try_into_panic() {
                    Ok(payload) => std::panic::resume_unwind(payload),
                    Err(e) => panic!("run-outcome scenario {} was cancelled: {e}", sc.prefix),
                }
            }
        }
    }
}

/// Delete every run-outcome object (by [`PREFIX`]) and wait until each is
/// gone: schedules first (so nothing fires mid-cleanup), then Snapshots (by
/// name, or by a run-outcome policy's config label), then policies, then the
/// hook pods (grace 0).
async fn purge_run_outcome_objects(client: &Client) -> anyhow::Result<()> {
    let ns = E2E_NAMESPACE;
    let ours = |n: &str| n.starts_with(PREFIX);
    let snap_ours = |s: &Snapshot| {
        ours(&s.name_any())
            || s.labels()
                .get("kopiur.home-operations.com/config")
                .is_some_and(|p| ours(p))
    };
    purge(
        &Api::<SnapshotSchedule>::namespaced(client.clone(), ns),
        |o| ours(&o.name_any()),
    )
    .await?;
    purge(&Api::<Snapshot>::namespaced(client.clone(), ns), snap_ours).await?;
    purge(
        &Api::<SnapshotPolicy>::namespaced(client.clone(), ns),
        |o| ours(&o.name_any()),
    )
    .await?;
    purge(&Api::<Pod>::namespaced(client.clone(), ns), |o| {
        ours(&o.name_any())
    })
    .await
}

/// Delete (grace 0) every object of `api` matching `pred`, then wait until
/// none is left. An error names the kind and the objects still present.
async fn purge<K, P>(api: &Api<K>, pred: P) -> anyhow::Result<()>
where
    K: kube::Resource + Clone + serde::de::DeserializeOwned + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
    P: Fn(&K) -> bool,
{
    let pred = &pred;
    let matching = || async move {
        let list = api.list(&ListParams::default()).await?;
        Ok::<_, kube::Error>(
            list.items
                .into_iter()
                .filter(|o| pred(o))
                .map(|o| o.name_any())
                .collect::<Vec<_>>(),
        )
    };
    let names = matching().await.unwrap_or_default();
    let dp = DeleteParams {
        grace_period_seconds: Some(0),
        ..DeleteParams::default()
    };
    for n in &names {
        release_hold(api, n).await;
        let _ = api.delete(n, &dp).await;
    }
    let kind = K::kind(&Default::default()).to_string();
    wait_until(
        &format!("run-outcome {kind}s deleted"),
        default_timeout(),
        poll_interval(),
        || async { Ok(matching().await?.is_empty().then_some(())) },
    )
    .await
    .map_err(|e| anyhow::anyhow!("run-outcome cleanup of {kind}s {names:?}: {e}"))
}

/// Drop this suite's [`HOLD_FINALIZER`] from `name` if it carries it, so a
/// scenario that panicked while holding an object never wedges its cleanup.
/// The patch pins the read `resourceVersion`; a conflict is retried by the
/// next purge pass (the wait below then reports the object by name).
pub(super) async fn release_hold<K>(api: &Api<K>, name: &str)
where
    K: kube::Resource + Clone + serde::de::DeserializeOwned + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    let Ok(Some(obj)) = api.get_opt(name).await else {
        return;
    };
    let finalizers = obj.meta().finalizers.clone().unwrap_or_default();
    if !finalizers.iter().any(|f| f == HOLD_FINALIZER) {
        return;
    }
    let kept: Vec<&String> = finalizers.iter().filter(|f| *f != HOLD_FINALIZER).collect();
    let patch = serde_json::json!({ "metadata": {
        "finalizers": kept,
        "resourceVersion": obj.meta().resource_version,
    } });
    if let Err(e) = api
        .patch(name, &PatchParams::default(), &Patch::Merge(patch))
        .await
    {
        eprintln!("[run_outcome] could not release {HOLD_FINALIZER} on {name}: {e}");
    }
}
