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
        purge_run_outcome_objects(&sc.client).await;
        ensure_run_outcome_world(&sc.client, &sc.pod()).await;
        let outcome = tokio::spawn(body(sc.clone())).await;
        purge_run_outcome_objects(&sc.client).await;
        match outcome {
            Ok(()) => {}
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            Err(e) => panic!("run-outcome scenario {} was cancelled: {e}", sc.prefix),
        }
    }
}

/// Delete every run-outcome object (by [`PREFIX`]) and wait until each is
/// gone: schedules first (so nothing fires mid-cleanup), then Snapshots (by
/// name, or by a run-outcome policy's config label), then policies, then the
/// hook pods (grace 0).
async fn purge_run_outcome_objects(client: &Client) {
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
    .await;
    purge(&Api::<Snapshot>::namespaced(client.clone(), ns), snap_ours).await;
    purge(
        &Api::<SnapshotPolicy>::namespaced(client.clone(), ns),
        |o| ours(&o.name_any()),
    )
    .await;
    purge(&Api::<Pod>::namespaced(client.clone(), ns), |o| {
        ours(&o.name_any())
    })
    .await;
}

/// Delete (grace 0) every object of `api` matching `pred`, then wait until
/// none is left.
async fn purge<K, P>(api: &Api<K>, pred: P)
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
    .unwrap_or_else(|e| panic!("run-outcome cleanup of {kind}s {names:?}: {e}"));
}
