//! A repository's job cap serializes its backups; an uncapped repository never queues.

use super::*;

// --- 1. the per-repository cap serializes backups ------------------------------

const CAP_SUBPATH: &str = "conc-cap";

/// `maxConcurrentJobs: 1` with two backups queued against one repository.
///
/// Four claims, and the invariant is the load-bearing one:
///
/// * **Never two live backup Jobs at once.** Asserted on every 1s poll for the
///   whole drain, so it holds regardless of how the two runs happen to interleave
///   — a timing-robust proof, unlike "the second one started later".
/// * The queued run surfaces `RepositorySlotAvailable=False`/`WaitingForSlot`,
///   so a human can see WHY it is Pending rather than guessing.
/// * **Both** reach `Succeeded` with a real `kopiaSnapshotID`. A cap that
///   serialized by dropping the loser would pass the invariant and be a
///   data-loss bug.
/// * The loser's condition ends `True`. That is the heal-ordering regression:
///   the flip is folded into the Job-creation status write, and any later
///   condition writer seeding from the stale reflector copy would resurrect the
///   `False` onto a run whose Job is already going.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn a_repository_cap_serializes_its_backups() -> anyhow::Result<()> {
    let Some(world) = World::connect().await else {
        return Ok(());
    };
    // MUST precede the slow-mover enable: the fixture writes its delay knobs into
    // the filesystem credentials Secret and fails fast if it does not exist yet.
    world.ensure(&[Need::Filesystem]).await?;
    let client: Client = world.client().clone();

    const REPO: &str = "e2e-conc-cap-repo";
    const POLICY: &str = "e2e-conc-cap-pol";
    const FIRST: &str = "e2e-conc-cap-1";
    const SECOND: &str = "e2e-conc-cap-2";

    ensure_capped_repo(&client, REPO, CAP_SUBPATH, Some(1)).await;
    ensure_policy(&client, POLICY, REPO).await;

    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // Only backups crawl: bootstrap and any restore stay full speed, so the
    // window under test is exactly the one the cap governs.
    let config = SlowMover::new(BACKUP_DELAY).ops(&[MoverOp::Snapshot]);
    let result = with_slow_mover_config(&world, config, || async {
        create_backup(&backups, FIRST, POLICY).await;
        create_backup(&backups, SECOND, POLICY).await;

        let mut saw_queued: BTreeSet<String> = BTreeSet::new();
        let deadline = Instant::now() + Duration::from_secs(420);
        loop {
            let live = live_jobs(&jobs, &[FIRST, SECOND]).await?;
            anyhow::ensure!(
                live <= 1,
                "maxConcurrentJobs=1 violated: {live} live backup Jobs against one repository"
            );
            for n in [FIRST, SECOND] {
                if slot_condition_status(&backups, n).await.as_deref() == Some("False") {
                    saw_queued.insert(n.to_string());
                }
            }
            let phases: Vec<String> = {
                let mut v = Vec::new();
                for n in [FIRST, SECOND] {
                    v.push(
                        status_json(&backups, n).await["phase"]
                            .as_str()
                            .unwrap_or("")
                            .to_string(),
                    );
                }
                v
            };
            if phases.iter().all(|p| p == "Succeeded") {
                break;
            }
            anyhow::ensure!(
                !phases.iter().any(|p| p == "Failed"),
                "a queued backup must be DEFERRED, never failed: phases={phases:?}"
            );
            anyhow::ensure!(
                Instant::now() < deadline,
                "the serialized backups did not both drain in time: phases={phases:?}"
            );
            tokio::time::sleep(INVARIANT_POLL).await;
        }

        anyhow::ensure!(
            !saw_queued.is_empty(),
            "with cap=1 and two simultaneous backups, one MUST have surfaced \
             {SLOT_CONDITION}=False — if neither did, the gate never ran"
        );
        // The reason is what a human reads in `kubectl describe`.
        for n in &saw_queued {
            let s = status_json(&backups, n).await;
            let cond = s["conditions"]
                .as_array()
                .and_then(|a| {
                    a.iter()
                        .find(|c| c["type"].as_str() == Some(SLOT_CONDITION))
                })
                .cloned()
                .unwrap_or_default();
            // Post-drain it must have HEALED — the same condition, now True.
            anyhow::ensure!(
                cond["status"].as_str() == Some("True")
                    && cond["reason"].as_str() == Some("SlotAcquired"),
                "the queued run's condition must heal to True/SlotAcquired once it \
                 launches (the heal-ordering regression), got {cond}"
            );
        }
        Ok(())
    })
    .await;

    // Both runs must have really backed something up — asserted OUTSIDE the slow
    // window so a fixture-restore failure cannot be mistaken for a backup fault.
    result?;
    assert_real_snapshot(&backups, FIRST).await?;
    assert_real_snapshot(&backups, SECOND).await?;

    cleanup(&client, &[REPO], &[POLICY], &[FIRST, SECOND]).await;
    Ok(())
}

// --- 3. the uncapped default is unchanged behavior -----------------------------

const UNCAPPED_SUBPATH: &str = "conc-uncapped";

/// The default install must be indistinguishable from a build without the gate.
///
/// A repository with no `spec.concurrency` at all: two simultaneous backups both
/// run, and NEITHER ever grows a `RepositorySlotAvailable` condition — absent,
/// not merely `True`. The distinction is the point: a gate that wrote the
/// condition unconditionally would add a status field (and a
/// `resourceVersion` bump, and a GitOps diff) to every backup in every existing
/// install that never asked for a cap.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn an_uncapped_repository_never_grows_the_slot_condition() -> anyhow::Result<()> {
    let Some(world) = World::connect().await else {
        return Ok(());
    };
    world.ensure(&[Need::Filesystem]).await?;
    let client: Client = world.client().clone();

    const REPO: &str = "e2e-conc-unc-repo";
    const POLICY: &str = "e2e-conc-unc-pol";
    const FIRST: &str = "e2e-conc-unc-1";
    const SECOND: &str = "e2e-conc-unc-2";

    ensure_capped_repo(&client, REPO, UNCAPPED_SUBPATH, None).await;
    ensure_policy(&client, POLICY, REPO).await;

    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // Slow movers here too — without them the two runs would never overlap and
    // "no condition appeared" would prove nothing.
    let config = SlowMover::new(BACKUP_DELAY).ops(&[MoverOp::Snapshot]);
    let result = with_slow_mover_config(&world, config, || async {
        create_backup(&backups, FIRST, POLICY).await;
        create_backup(&backups, SECOND, POLICY).await;

        let mut saw_overlap = false;
        let deadline = Instant::now() + Duration::from_secs(420);
        loop {
            if live_jobs(&jobs, &[FIRST, SECOND]).await? == 2 {
                saw_overlap = true;
            }
            for n in [FIRST, SECOND] {
                anyhow::ensure!(
                    slot_condition_status(&backups, n).await.is_none(),
                    "an UNCAPPED repository must never write {SLOT_CONDITION} at all \
                     (absent, not True) — {n} grew one"
                );
            }
            let mut all_done = true;
            for n in [FIRST, SECOND] {
                let phase = status_json(&backups, n).await["phase"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                anyhow::ensure!(phase != "Failed", "{n} failed on an uncapped repository");
                all_done &= phase == "Succeeded";
            }
            if all_done {
                break;
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "uncapped backups did not both finish in time"
            );
            tokio::time::sleep(INVARIANT_POLL).await;
        }
        anyhow::ensure!(
            saw_overlap,
            "the two uncapped backups never overlapped, so this scenario proved \
             nothing — the slow-mover window is too short or the fixture did not apply"
        );
        Ok(())
    })
    .await;

    result?;
    assert_real_snapshot(&backups, FIRST).await?;
    assert_real_snapshot(&backups, SECOND).await?;
    // Final state, after every follow-up heal pass: still no condition.
    for n in [FIRST, SECOND] {
        anyhow::ensure!(
            slot_condition_status(&backups, n).await.is_none(),
            "{n} grew {SLOT_CONDITION} after completing on an uncapped repository"
        );
    }

    cleanup(&client, &[REPO], &[POLICY], &[FIRST, SECOND]).await;
    Ok(())
}
