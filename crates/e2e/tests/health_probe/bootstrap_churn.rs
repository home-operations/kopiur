//! #273: a due probe finalizes instead of recreating the bootstrap Job forever.

use super::*;

// ---------------------------------------------------------------------------
// #273 — the bootstrap-Job churn guard.
//
// `probe_due` was derived from `status.health.lastProbeAt`, but the finished-Job
// branch deleted the Job and returned BEFORE `finalize_*` — the only writer of
// `lastProbeAt`. So the gate destroyed every Job whose completion would have
// cleared it: the `<name>-discovery` Job was recreated every ~15-25s forever,
// `status.health` stayed permanently empty, and `BackendReachable` was never
// written. Only Job-based backends (object stores, server, volume-backed
// filesystem) were affected; bare-path filesystem repos connect in-process.
//
// The fix is a launch-side attempt stamp (`status.health.probeAttemptAt`), so
// these guards assert BOTH halves of the contract: the Job stops churning, AND
// the probe still actually completes and publishes. A "fix" that simply stopped
// probing would pass the first assertion and fail the rest.
// ---------------------------------------------------------------------------

/// Probe cadence for the churn guards.
///
/// Deliberately far longer than [`CHURN_WINDOW`]: a CORRECT operator legitimately
/// creates and destroys one mover Job *per interval*, so the assertion has to
/// separate "one Job per interval" from "a Job every few seconds". At the 30s
/// webhook floor (`crates/api/src/validate/repository.rs`) the correct rate
/// (1/30s) and the buggy rate (~1/20s) differ by under 2x and the guard would be a
/// coin flip. At 10m they differ by ~30x.
const CHURN_PROBE_INTERVAL: &str = "10m";

const CHURN_PROBE_INTERVAL_SECS: u64 = 600;

/// How long the `<name>-discovery` Job is watched, measured from `Ready`.
const CHURN_WINDOW: Duration = Duration::from_secs(180);

/// Distinct `<name>-discovery` Job UIDs a CORRECT operator may produce inside
/// [`CHURN_WINDOW`]:
///
/// ```text
///   ceil(window / interval)   periodic probes that may legitimately fire
/// + 1                         the FIRST probe, always immediately due:
///                             `refresh_due(None, ..)` is true until
///                             `status.health.lastProbeAt` is first stamped
/// + 1                         the initial bootstrap Job, still present when the
///                             window opens (`finalize_*` deletes it only for a
///                             probe run)
/// ```
///
/// = `ceil(180/600) + 2` = 3. A correct run observes exactly 2; the buggy code
/// produces 9-12 and is still climbing when the window closes.
const MAX_BOOTSTRAP_JOB_UIDS: usize =
    (CHURN_WINDOW.as_secs() as usize).div_ceil(CHURN_PROBE_INTERVAL_SECS as usize) + 2;

/// The `spec.health` block shared by both churn guards.
fn churn_health_spec() -> serde_json::Value {
    serde_json::json!({
        "probe": { "enabled": true, "interval": CHURN_PROBE_INTERVAL, "failureThreshold": 1 }
    })
}

/// Sample the `<name>-discovery` Job's `metadata.uid` every [`poll_interval`] for
/// `window`, returning every DISTINCT uid seen.
///
/// A missing Job (the gap between a delete and the next create) and a transient API
/// error both count as "no sample". Under-sampling can only LOWER the count, so it
/// can never turn a correct run red — it only makes the guard more forgiving of the
/// bug, never the reverse.
async fn distinct_bootstrap_job_uids(
    jobs: &Api<Job>,
    job_name: &str,
    window: Duration,
) -> BTreeSet<String> {
    let deadline = Instant::now() + window;
    let mut seen = BTreeSet::new();
    while Instant::now() < deadline {
        if let Ok(Some(job)) = jobs.get_opt(job_name).await
            && let Some(uid) = job.uid()
        {
            seen.insert(uid);
        }
        tokio::time::sleep(poll_interval()).await;
    }
    seen
}

/// Assert the shared post-`Ready` contract: bounded Job churn, a stamped
/// `lastProbeAt` that post-dates `Ready`, `BackendReachable=True`, and an
/// unchanged `Ready` phase.
async fn assert_probe_finalizes_without_churn(
    jobs: &Api<Job>,
    job_name: &str,
    ready_at: chrono::DateTime<chrono::Utc>,
    status_now: impl AsyncFn() -> serde_json::Value,
) {
    // THE #273 ASSERTION. Buggy: ~9-12 UIDs. Fixed: exactly 2.
    let uids = distinct_bootstrap_job_uids(jobs, job_name, CHURN_WINDOW).await;
    assert!(
        uids.len() <= MAX_BOOTSTRAP_JOB_UIDS,
        "#273 bootstrap-Job hot-loop: {} distinct {job_name} Jobs in {CHURN_WINDOW:?} at \
         probe interval {CHURN_PROBE_INTERVAL} (bound {MAX_BOOTSTRAP_JOB_UIDS}) — the probe \
         is recycling its Job without ever finalizing it, so status.health.lastProbeAt is \
         never stamped and the probe stays permanently due. UIDs: {uids:?}",
        uids.len()
    );

    // ... and it must be a probe that actually RAN, not a probe switched off. Both of
    // these are written only by the finalize path, which is unreachable on buggy code.
    // Wait specifically for a POST-Ready stamp: since #345 M3 the bootstrap
    // success SEEDS `lastProbeAt` (so a fresh repo doesn't probe immediately),
    // and the caller backdates that seed to arm the timer — both of those
    // values predate `ready_at`, so "first value present" would read the seed,
    // not the probe. Only a probe that connected after Ready satisfies this.
    let probed_at = wait_until(
        "status.health.lastProbeAt is stamped by a post-Ready probe",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(status_now()
                .await
                .pointer("/health/lastProbeAt")
                .and_then(|v| v.as_str())
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.with_timezone(&chrono::Utc))
                .filter(|d| *d >= ready_at))
        },
    )
    .await
    .expect(
        "a probe must FINALIZE and stamp status.health.lastProbeAt past Ready — it is the \
         only input to the probe timer, so an unstamped probe re-fires forever (#273)",
    );
    assert!(
        probed_at >= ready_at,
        "lastProbeAt {probed_at} predates Ready ({ready_at}) — that is the initial \
         bootstrap being re-read, not a probe that connected"
    );

    let s = status_now().await;
    assert_eq!(
        condition(&s, "BackendReachable", "status").as_deref(),
        Some("True"),
        "a completed healthy probe must publish BackendReachable=True; status: {s}"
    );
    assert_eq!(
        s.get("phase").and_then(|p| p.as_str()),
        Some("Ready"),
        "a healthy probe must never move the phase"
    );
}

/// #273: a probe-enabled `Repository` on an object store must FINALIZE its probe
/// instead of recycling the `<name>-discovery` Job forever.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn probe_finalizes_instead_of_recreating_the_bootstrap_job() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio])
        .await
        .expect("provision MinIO + buckets");
    let client = world.client().clone();

    let name = "e2e-probe-churn";
    let job_name = format!("{name}-discovery");
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    clear_leftover(&repos, name).await;
    let mut spec = probe_repository_json(name, consts::BUCKET_PROBE_CHURN_REPO);
    spec["spec"]["health"] = churn_health_spec();
    repos
        .create(
            &PostParams::default(),
            &serde_json::from_value(spec).expect("Repository JSON deserializes"),
        )
        .await
        .expect("create Repository");

    wait_until(
        &format!("{name} Ready"),
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_value(&repos.get(name).await?);
            Ok((s.get("phase").and_then(|p| p.as_str()) == Some("Ready")).then_some(()))
        },
    )
    .await
    .expect("repository becomes Ready");
    let ready_at = chrono::Utc::now();

    // #345 M3 seeds `lastProbeAt` at bootstrap success, so a freshly-Ready
    // repository deliberately does NOT probe immediately (no fleet-wide
    // probe-Job storm at upgrade) — but this guard needs a probe to actually
    // run inside CHURN_WINDOW. Backdate the seed past the 10m interval so the
    // timer is due NOW; the probe must then launch, finalize, and re-stamp a
    // post-Ready `lastProbeAt` (the #273 contract this test pins).
    let backdated =
        (ready_at - chrono::Duration::seconds(CHURN_PROBE_INTERVAL_SECS as i64 + 60)).to_rfc3339();
    repos
        .patch_status(
            name,
            &PatchParams::default(),
            &Patch::Merge(
                serde_json::json!({ "status": { "health": { "lastProbeAt": backdated } } }),
            ),
        )
        .await
        .expect("backdate the seeded lastProbeAt to arm the probe timer");

    assert_probe_finalizes_without_churn(&jobs, &job_name, ready_at, async || {
        status_value(&repos.get(name).await.expect("get Repository"))
    })
    .await;

    let _ = repos.delete(name, &DeleteParams::default()).await;
}

/// #273 on the kind the issue was actually reported against. `cluster_repository.rs`
/// is a hand-copied twin of `repository.rs`, so the guard must cover both or the
/// reported path stays unguarded.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn cluster_repository_probe_finalizes_instead_of_recreating_the_bootstrap_job() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio])
        .await
        .expect("provision MinIO + buckets");
    let client = world.client().clone();

    let name = "e2e-probe-churn-crepo";
    let job_name = format!("{name}-discovery");
    let repos: Api<ClusterRepository> = Api::all(client.clone());
    // A ClusterRepository's bootstrap Job lands in the credential Secret's namespace,
    // which the spec below pins to E2E_NAMESPACE.
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    clear_leftover(&repos, name).await;
    let cr = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "ClusterRepository",
        "metadata": { "name": name },
        "spec": {
            "backend": { "s3": {
                "bucket": consts::BUCKET_PROBE_CHURN_CREPO,
                "endpoint": consts::MINIO_ENDPOINT,
                "region": "us-east-1",
                "tls": { "disableTls": true },
                "auth": { "secretRef": { "name": consts::SECRET_S3_CREDS, "namespace": E2E_NAMESPACE } }
            }},
            "encryption": {
                "passwordSecretRef": {
                    "name": consts::SECRET_S3_CREDS,
                    "namespace": E2E_NAMESPACE,
                    "key": "KOPIA_PASSWORD"
                }
            },
            "create": { "enabled": true },
            "allowedNamespaces": { "all": true },
            "maintenance": { "enabled": false },
            "health": churn_health_spec(),
        }
    });
    repos
        .create(
            &PostParams::default(),
            &serde_json::from_value(cr).expect("ClusterRepository JSON deserializes"),
        )
        .await
        .expect("create ClusterRepository");

    wait_until(
        &format!("{name} Ready"),
        default_timeout(),
        poll_interval(),
        || async {
            let s = cluster_status_value(&repos.get(name).await?);
            Ok((s.get("phase").and_then(|p| p.as_str()) == Some("Ready")).then_some(()))
        },
    )
    .await
    .expect("cluster repository becomes Ready");
    let ready_at = chrono::Utc::now();

    // Same seed-backdating as the namespaced twin: arm the probe timer so a
    // probe actually runs inside CHURN_WINDOW (see the comment there).
    let backdated =
        (ready_at - chrono::Duration::seconds(CHURN_PROBE_INTERVAL_SECS as i64 + 60)).to_rfc3339();
    repos
        .patch_status(
            name,
            &PatchParams::default(),
            &Patch::Merge(
                serde_json::json!({ "status": { "health": { "lastProbeAt": backdated } } }),
            ),
        )
        .await
        .expect("backdate the seeded lastProbeAt to arm the probe timer");

    assert_probe_finalizes_without_churn(&jobs, &job_name, ready_at, async || {
        cluster_status_value(&repos.get(name).await.expect("get ClusterRepository"))
    })
    .await;

    let _ = repos.delete(name, &DeleteParams::default()).await;
}
