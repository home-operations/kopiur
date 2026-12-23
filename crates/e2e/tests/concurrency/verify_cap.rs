//! A repository's verify cap (`spec.concurrency.maxConcurrentVerifyJobs`,
//! issue #892) serializes verifications across policies, surfaces the wait as
//! `VerificationQueued`, and still lets every policy verify.

use super::*;

use kopiur_e2e::{default_timeout, poll_interval};

const VERIFY_SUBPATH: &str = "conc-verify-cap";

/// The policy condition the verify queue writes.
const QUEUED_CONDITION: &str = "VerificationQueued";

/// The label every verify Job carries for the cap's count.
const VERIFY_POOL_LABEL: &str = "kopiur.home-operations.com/verify-pool";

/// The label naming a verify Job's policy.
const VERIFY_INSTANCE_LABEL: &str = "kopiur.home-operations.com/verify";

/// How long each slow verify holds its slot: long enough that two due
/// verifies of an every-minute cron overlap for many 1s polls.
const VERIFY_DELAY: Duration = Duration::from_secs(45);

/// Create a filesystem `Repository` with `maxConcurrentVerifyJobs: cap`, read
/// the field back (a stale CRD schema would prune it and leave the scenario
/// proving nothing), and wait for it to be Ready.
async fn ensure_verify_capped_repo(client: &Client, name: &str, cap: u32) {
    ensure_repo(client, VERIFY_SUBPATH).await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &repos,
        &cr(repository_json(
            name,
            VERIFY_SUBPATH,
            serde_json::json!({ "concurrency": { "maxConcurrentVerifyJobs": cap } }),
        )),
        "create the verify-capped Repository",
    )
    .await;
    let created = repos.get(name).await.expect("read back the Repository");
    let got = created
        .spec
        .concurrency
        .as_ref()
        .and_then(|c| c.max_concurrent_verify_jobs);
    assert_eq!(
        got,
        Some(cap),
        "spec.concurrency.maxConcurrentVerifyJobs must land on {name}, got {got:?}"
    );
    wait_phase(&repos, name, "Ready").await.expect("repo Ready");
}

/// The LIVE verify Jobs of `policies`, after asserting every verify Job of
/// theirs carries the verify-pool label (an unlabelled one is invisible to
/// the cap's count).
async fn live_verify_jobs(jobs: &Api<Job>, policies: &[&str]) -> anyhow::Result<Vec<String>> {
    let mut live = Vec::new();
    for policy in policies {
        let lp = ListParams::default().labels(&format!(
            "app.kubernetes.io/component=verify,{VERIFY_INSTANCE_LABEL}={policy}"
        ));
        for job in jobs.list(&lp).await?.items {
            let name = job.metadata.name.clone().unwrap_or_default();
            anyhow::ensure!(
                job.metadata
                    .labels
                    .as_ref()
                    .is_some_and(|l| l.contains_key(VERIFY_POOL_LABEL)),
                "verify Job {name} carries no {VERIFY_POOL_LABEL} label, so the cap \
                 cannot count it"
            );
            if !job_is_terminal(&job) {
                live.push(name);
            }
        }
    }
    Ok(live)
}

/// `status.lastVerified` of a policy, if stamped.
async fn last_verified(policies: &Api<SnapshotPolicy>, name: &str) -> Option<String> {
    status_json(policies, name).await["lastVerified"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Turn quick verification on (every minute) or off for a policy.
async fn set_quick_verify(
    policies: &Api<SnapshotPolicy>,
    name: &str,
    on: bool,
) -> anyhow::Result<()> {
    let verification = match on {
        true => serde_json::json!({ "quick": { "schedule": { "cron": "* * * * *" } } }),
        false => serde_json::Value::Null,
    };
    policies
        .patch(
            name,
            &PatchParams::default(),
            &Patch::Merge(&serde_json::json!({ "spec": { "verification": verification } })),
        )
        .await?;
    Ok(())
}

/// `maxConcurrentVerifyJobs: 1` with two policies on one repository, both
/// due for a quick verify every minute, and verifies slowed to 45s.
///
/// The claims, the first being the load-bearing one:
///
/// * **Never two live verify Jobs at once** on the repository, asserted on
///   every 1s poll for the whole run, so it holds however the two policies
///   interleave.
/// * The waiting policy surfaces `VerificationQueued=True` /
///   `WaitingForVerifySlot`, so a held verify does not look stuck.
/// * **Both** policies stamp a `status.lastVerified` NEWER than the one they
///   had before the run. A cap that serialized by starving one policy would
///   pass the invariant and silently stop verifying its backups.
/// * Once nothing waits (verification turned off), the condition heals to
///   `False`: `NotWaitingForVerifySlot` (verification was removed, so no slot
///   was acquired), or `VerifySlotAcquired` if the last pass admitted a cell.
///
/// This would fail on the pre-#892 operator: both policies' verifies would
/// run side by side (the invariant), and no `VerificationQueued` would appear.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn a_verify_cap_serializes_verifications_across_policies() -> anyhow::Result<()> {
    let Some(world) = World::connect().await else {
        return Ok(());
    };
    // MUST precede the slow-mover enable (the fixture writes its delay knobs
    // into the filesystem credentials Secret).
    world.ensure(&[Need::Filesystem]).await?;
    let client: Client = world.client().clone();

    const REPO: &str = "e2e-vcap-repo";
    const P1: &str = "e2e-vcap-p1";
    const P2: &str = "e2e-vcap-p2";
    const SEED1: &str = "e2e-vcap-seed-1";
    const SEED2: &str = "e2e-vcap-seed-2";

    ensure_verify_capped_repo(&client, REPO, 1).await;
    ensure_policy(&client, P1, REPO).await;
    ensure_policy(&client, P2, REPO).await;

    // A verifiable snapshot per policy first (the #168 gate holds verification
    // until one exists), at full mover speed.
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_backup(&backups, SEED1, P1).await;
    create_backup(&backups, SEED2, P2).await;
    assert_real_snapshot(&backups, SEED1).await?;
    assert_real_snapshot(&backups, SEED2).await?;

    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // Only verifies crawl, so the window under test is exactly the one the
    // verify cap governs.
    // What each policy's `lastVerified` says BEFORE this run turns
    // verification on. A rerun against a cluster a killed run left behind
    // finds both policies already stamped; "is stamped" would then pass at
    // once and prove nothing, so the run must see a NEWER value.
    let baseline = [
        last_verified(&policies, P1).await,
        last_verified(&policies, P2).await,
    ];

    let config = SlowMover::new(VERIFY_DELAY).ops(&[MoverOp::Verify]);
    let result = with_slow_mover_config(&world, config, || async {
        set_quick_verify(&policies, P1, true).await?;
        set_quick_verify(&policies, P2, true).await?;

        let mut saw_queued: BTreeSet<String> = BTreeSet::new();
        let deadline = Instant::now() + Duration::from_secs(600);
        loop {
            let live = live_verify_jobs(&jobs, &[P1, P2]).await?;
            anyhow::ensure!(
                live.len() <= 1,
                "maxConcurrentVerifyJobs=1 violated: {} live verify Jobs on one \
                 repository: {live:?}",
                live.len()
            );
            for p in [P1, P2] {
                if condition_status(&policies, p, QUEUED_CONDITION)
                    .await
                    .as_deref()
                    == Some("True")
                {
                    saw_queued.insert(p.to_string());
                }
            }
            let stamped = [
                last_verified(&policies, P1).await,
                last_verified(&policies, P2).await,
            ];
            let both_verified_now = stamped
                .iter()
                .zip(&baseline)
                .all(|(now, before)| now.is_some() && now != before);
            if !saw_queued.is_empty() && both_verified_now {
                break;
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "the capped verifies did not both stamp a NEW lastVerified (with a queue \
                 observed) in time: lastVerified={stamped:?}, before the run={baseline:?}, \
                 queued={saw_queued:?}"
            );
            tokio::time::sleep(INVARIANT_POLL).await;
        }

        // The waiting policy's condition carried the documented reason.
        for p in &saw_queued {
            let s = status_json(&policies, p).await;
            let cond = s["conditions"]
                .as_array()
                .and_then(|a| {
                    a.iter()
                        .find(|c| c["type"].as_str() == Some(QUEUED_CONDITION))
                })
                .cloned()
                .unwrap_or_default();
            anyhow::ensure!(
                matches!(
                    cond["reason"].as_str(),
                    Some("WaitingForVerifySlot" | "VerifySlotAcquired")
                ),
                "{p}: unexpected {QUEUED_CONDITION} reason: {cond}"
            );
        }

        // Stop new verifies; once nothing waits the condition heals.
        set_quick_verify(&policies, P1, false).await?;
        set_quick_verify(&policies, P2, false).await?;
        for p in saw_queued.clone() {
            wait_until(
                "VerificationQueued heals to False once nothing waits",
                default_timeout(),
                poll_interval(),
                || {
                    let policies = policies.clone();
                    let p = p.clone();
                    async move {
                        let s = status_json(&policies, &p).await;
                        let healed = s["conditions"].as_array().is_some_and(|a| {
                            a.iter().any(|c| {
                                c["type"].as_str() == Some(QUEUED_CONDITION)
                                    && c["status"].as_str() == Some("False")
                                    && matches!(
                                        c["reason"].as_str(),
                                        Some("NotWaitingForVerifySlot" | "VerifySlotAcquired")
                                    )
                            })
                        });
                        Ok(healed.then_some(()))
                    }
                },
            )
            .await?;
        }
        Ok(())
    })
    .await;

    // On EVERY path, as `with_slow_mover_config` restores the mover on every
    // path: a failure above must not leave two policies verifying every
    // minute in the shared cluster, where they would hold this repository's
    // only verify slot and keep the slow mover's window busy for whatever
    // runs next. Verification off first (so no new Job is minted while the
    // objects are deleted), then the objects.
    for p in [P1, P2] {
        if let Err(e) = set_quick_verify(&policies, p, false).await {
            eprintln!("[verify_cap] could not turn verification off on {p}: {e:#}");
        }
    }
    cleanup(&client, &[REPO], &[P1, P2], &[SEED1, SEED2]).await;
    result
}
