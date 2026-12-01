//! `concurrencyPolicy: Replace` cancels the running backup, and its victim is breaker-exempt.

use super::*;

mod fixtures;

use fixtures::*;

/// `concurrencyPolicy: Replace` end to end, on an UNCAPPED repository.
///
/// The uncapped part is load-bearing, not incidental: with a pool cap in play a
/// due slot whose would-be victim is PARKED behind that cap does not replace
/// anything at all — it raises `ReplacementHeld` and waits, because cancelling a
/// queued run frees no capacity. This scenario must exercise the REPLACEMENT, so
/// the repository carries no cap and the victim is genuinely `Running` with a
/// live mover Job before the next slot arrives (asserted, not assumed).
///
/// Five claims:
///
/// * **The prior run is cancelled.** Its mover Job is deleted and its CR goes
///   away entirely — not merely terminating. Full disappearance is the sharp
///   form: a HELD deletion would sit terminating forever.
/// * **A `ReplacedActiveRun` Normal Event names the victim**, so an operator
///   reading `kubectl describe` sees why a backup vanished mid-run instead of
///   discovering a gap.
/// * **The replacement really backs something up** — `Succeeded` with a real
///   `kopiaSnapshotID`. A `Replace` that only cancelled would pass every
///   liveness check and be a data-loss bug.
/// * **The victim is EXEMPT from a breaker that is demonstrably firing** — the
///   `pruned-by: replaced-run` stamping proof. Read the mechanism carefully,
///   because the obvious version of this assertion is vacuous:
///
///   `pending_members` (`controller::snapshot::batch`) only counts a terminating
///   `Snapshot` that owns a `status.snapshot.kopiaSnapshotID`. A `Replace` victim
///   is unfinished BY CONSTRUCTION — its mover was still running, so it committed
///   no manifest — and therefore can never contribute to the breaker's pending
///   count no matter how it is classified. Arming a low threshold and asserting
///   "nothing was held" would pass just as happily with the stamp stripped out.
///
///   So the breaker is tripped by something that CAN count: [`DECOYS`], three
///   previously-`Succeeded` Snapshots (real manifests, `deletionPolicy: Delete`)
///   on this same repository, bulk-deleted into a HELD wave at
///   `deletionProtection.threshold: 1`. The scenario then asserts BOTH halves at
///   once — the decoy wave stays HELD (`DeletionHeld=True`/`MassDeletionBreaker`,
///   repo `MassDeletionHeld=True`) for the whole replacement window, while the
///   `Replace` victim sails straight through it and disappears entirely, never
///   carrying `DeletionHeld`.
///
///   That makes stripping the stamp a FAILING mutation. Unstamped, the victim's
///   `counts_toward_breaker` is `true` (`breaker_relevant(None)`, and its plan at
///   `BreakerState::Allowed` is `DeleteSnapshot`: `Origin::Scheduled` with no
///   `spec.deletionPolicy` resolves to `Delete`), so `breaker_applies` holds and
///   the repo-wide state the decoys already pushed to `Held` routes it to
///   `plan_external(Delete, Held)` → `HoldSnapshotDeletion`. That executor keeps
///   the finalizer and writes `DeletionHeld=True` BEFORE any manifest check (the
///   "no recorded kopia snapshot → just release" short-circuit lives inside the
///   `DeleteSnapshot` executor, which a Hold never reaches) — so the victim would
///   sit terminating forever and two assertions here would fail.
/// * **The schedule's status advances** — `lastSchedule` names the replacement
///   slot and its child.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn replace_cancels_the_running_backup_and_its_victim_is_breaker_exempt() -> anyhow::Result<()>
{
    let Some(world) = World::connect().await else {
        return Ok(());
    };
    world.ensure(&[Need::Filesystem]).await?;
    let client: Client = world.client().clone();

    const REPO: &str = "e2e-conc-repl-repo";
    const POLICY: &str = "e2e-conc-repl-pol";
    const DECOY_POLICY: &str = "e2e-conc-repl-dec-pol";
    const SCHEDULE: &str = "e2e-conc-repl-sched";

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let events: Api<Event> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // No `spec.concurrency` at all (see the doc comment), managed maintenance
    // off so the repository contributes no unrelated mover Jobs, and the breaker
    // DISARMED for now so the retry reset below can delete leftovers. The fast
    // catalog refresh is the same knob `mass_deletion`'s breaker scenarios use:
    // the repository's `MassDeletionHeld` condition is written LAZILY on the
    // repo's own reconcile cadence, so without a prompt re-reconcile the arming
    // handshake below would sit waiting on a condition that is merely late.
    ensure_repo(&client, REPLACE_SUBPATH).await;
    create_idempotent(
        &repos,
        &cr(repository_json(
            REPO,
            REPLACE_SUBPATH,
            serde_json::json!({
                "deletionProtection": { "threshold": 0 },
                "maintenance": { "enabled": false },
                "catalog": { "periodicRefresh": true, "refreshInterval": "30s" },
            }),
        )),
        "create Repository",
    )
    .await;
    set_deletion_threshold(&repos, REPO, 0).await?;
    wait_phase(&repos, REPO, "Ready").await.expect("repo Ready");
    ensure_policy(&client, POLICY, REPO).await;
    // The decoys get their OWN policy with a roomy `keepLatest`, mirroring
    // `mass_deletion`'s manual-vs-scheduled split: retention is label-scoped, so
    // this keeps the schedule's GFS prune (which is breaker-EXEMPT and would
    // quietly drain the wave) away from the decoy set entirely.
    let decoy_policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &decoy_policies,
        &cr(snapshot_policy_json(
            E2E_NAMESPACE,
            DECOY_POLICY,
            "Repository",
            REPO,
            serde_json::json!({
                "identity": { "username": DECOY_POLICY, "hostname": "e2e" },
                "retention": { "keepLatest": 20 },
            }),
        )),
        "create decoy SnapshotPolicy",
    )
    .await;
    reset_replace_fixtures(&schedules, &backups, SCHEDULE, &DECOYS).await?;

    // Seed the decoys at FULL SPEED (outside the fixture window) so each owns a
    // real kopia manifest — the property `pending_members` requires before a
    // terminating Snapshot counts toward the breaker at all.
    for name in DECOYS {
        create_idempotent(
            &backups,
            &cr(snapshot_json(
                E2E_NAMESPACE,
                name,
                DECOY_POLICY,
                serde_json::json!({ "deletionPolicy": "Delete" }),
            )),
            "create decoy Snapshot",
        )
        .await;
    }
    for name in DECOYS {
        assert_real_snapshot(&backups, name).await?;
    }

    // ARM the breaker at its most sensitive setting, now that nothing is left to
    // clean up. The patch bumps the repository's generation, so wait out the
    // reconcile it triggers before any backup depends on the repository.
    set_deletion_threshold(&repos, REPO, 1).await?;
    wait_phase(&repos, REPO, "Ready")
        .await
        .expect("repo Ready after arming the breaker");

    // TRIP the breaker: bulk-delete the decoys into a wave that must be HELD.
    // Three of them against `threshold: 1` for the reason `mass_deletion`'s
    // scenarios use a margin — a delete whose reconcile beats the reflector's
    // view of its own deletionTimestamp could momentarily count zero pending and
    // slip through; the survivors still satisfy `1 >= 1`.
    for name in DECOYS {
        backups.delete(name, &DeleteParams::default()).await?;
    }
    // Settle the deletionTimestamps before reading the breaker, the same guard
    // `mass_deletion::delete_snapshots_and_settle` applies: a loaded box must not
    // let a delete slip past a threshold check before the API even shows it.
    wait_until(
        "every decoy shows a deletionTimestamp",
        Duration::from_secs(120),
        INVARIANT_POLL,
        || async {
            for name in DECOYS {
                match backups.get_opt(name).await? {
                    // Already drained (it beat the breaker) counts as settled.
                    None => continue,
                    Some(s) if s.metadata.deletion_timestamp.is_some() => continue,
                    Some(_) => return Ok(None),
                }
            }
            Ok(Some(()))
        },
    )
    .await?;
    wait_condition(&repos, REPO, MASS_DELETION_HELD_CONDITION, "True")
        .await
        .expect(
            "the decoy wave must trip the repository breaker — without a FIRING breaker the \
             victim's exemption below would prove nothing",
        );
    let held_decoy = wait_until(
        "a decoy Snapshot is HELD by the mass-deletion breaker",
        Duration::from_secs(300),
        INVARIANT_POLL,
        || async {
            for name in DECOYS {
                if condition_status(&backups, name, DELETION_HELD_CONDITION)
                    .await
                    .as_deref()
                    == Some("True")
                {
                    return Ok(Some(name));
                }
            }
            Ok(None)
        },
    )
    .await?;
    let held = wait_condition(&backups, held_decoy, DELETION_HELD_CONDITION, "True").await?;
    anyhow::ensure!(
        held["reason"].as_str() == Some(MASS_DELETION_BREAKER_REASON),
        "the decoy must be held by the BREAKER specifically, got {held}"
    );

    // Only backups crawl: the bootstrap already ran at full speed above, and a
    // slow repository-side Job would add nothing but wall time.
    let config = SlowMover::new(REPLACE_DELAY).ops(&[MoverOp::Snapshot]);
    let result = with_slow_mover_config(&world, config, || async {
        schedules
            .create(
                &PostParams::default(),
                &cr::<SnapshotSchedule>(serde_json::json!({
                    "apiVersion": "kopiur.home-operations.com/v1alpha1",
                    "kind": "SnapshotSchedule",
                    "metadata": { "name": SCHEDULE, "namespace": E2E_NAMESPACE },
                    "spec": {
                        "policyRef": { "name": POLICY },
                        "schedule": { "cron": "* * * * *", "concurrencyPolicy": "Replace" },
                    }
                })),
            )
            .await?;
        // The field must have LANDED: a `concurrencyPolicy` pruned by a stale CRD
        // schema would silently leave the schedule at the `Forbid` default, where
        // nothing is ever replaced and this scenario would fail minutes later as
        // "no replacement happened".
        let created = schedules.get(SCHEDULE).await?;
        anyhow::ensure!(
            created.spec.schedule.concurrency_policy == kopiur_api::ConcurrencyPolicy::Replace,
            "spec.schedule.concurrencyPolicy must land as Replace, got {:?}",
            created.spec.schedule.concurrency_policy
        );

        // 1. A slot fires and its child reaches `Running` with a LIVE mover Job.
        //    This is what makes the replacement about a genuinely in-flight run
        //    rather than a `Pending` one that never started.
        let victim = wait_until(
            "a scheduled backup is Running with a live mover Job",
            Duration::from_secs(300),
            INVARIANT_POLL,
            || async {
                for name in schedule_children(&backups, SCHEDULE).await? {
                    let running =
                        status_json(&backups, &name).await["phase"].as_str() == Some("Running");
                    if running && live_jobs(&jobs, &[name.as_str()]).await? == 1 {
                        return Ok(Some(name));
                    }
                }
                Ok(None)
            },
        )
        .await?;

        // 2. The NEXT slot must replace it. `REPLACE_DELAY` makes that a
        //    certainty rather than a race: the victim cannot reach a terminal
        //    phase before the slot 60s from now. Polled with the breaker and
        //    hold invariants inline — `wait_until` treats an `Err` as "not ready
        //    yet", so an assertion cannot live inside its closure.
        //
        //    The never-`True` invariants read conditions through
        //    `condition_status`, which reports an API error as "condition
        //    absent" — best-effort polling, in keeping with `wait_until`'s own
        //    blip tolerance. A missed poll can only WEAKEN such an assertion,
        //    never invent a violation, and the states involved persist for many
        //    polls. The must-be-`True` breaker check is the other polarity, so it
        //    goes through `condition_status_checked` and skips the poll on an
        //    API error rather than reading the blip as the breaker relaxing.
        let mut replacement = None;
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            // The breaker must still be FIRING throughout, or the victim's
            // clean exit below proves nothing about its exemption.
            if let Ok(held) =
                condition_status_checked(&repos, REPO, MASS_DELETION_HELD_CONDITION).await
            {
                anyhow::ensure!(
                    held.as_deref() == Some("True"),
                    "the decoy wave must stay HELD for the whole replacement window — a \
                     breaker that fell back below threshold would make the victim's \
                     exemption vacuous"
                );
            }
            anyhow::ensure!(
                condition_status(&backups, &victim, DELETION_HELD_CONDITION)
                    .await
                    .as_deref()
                    != Some("True"),
                "the `Replace` victim must be EXEMPT from the (currently firing) \
                 mass-deletion breaker: it is stamped `pruned-by: replaced-run`, an \
                 OPERATOR prune, and operator prunes are never held"
            );
            anyhow::ensure!(
                condition_status(&schedules, SCHEDULE, REPLACEMENT_HELD_CONDITION)
                    .await
                    .as_deref()
                    != Some("True"),
                "{REPLACEMENT_HELD_CONDITION} must be unreachable on an UNCAPPED \
                 repository — if it fired, the victim was parked rather than Running \
                 and this scenario tested the hold path, not the replacement"
            );
            let victim_going = match backups.get_opt(&victim).await? {
                None => true,
                Some(s) => s.metadata.deletion_timestamp.is_some(),
            };
            if victim_going {
                // The newest child NEWER THAN the victim. Children are named
                // `<schedule>-<YYYYmmddHHMMSS>` — fixed width, so lexicographic
                // order IS chronological order. Strictly-newer rather than
                // merely not-equal: a child OLDER than the victim can only be
                // one wedged from an earlier slot, and picking it would fail
                // this scenario for something it is not testing. `max` rather
                // than `find` because a poll that lagged a whole slot interval
                // would otherwise be free to pick an already-superseded child
                // and then assert "Succeeded" against a run that was itself
                // cancelled.
                replacement = schedule_children(&backups, SCHEDULE)
                    .await?
                    .into_iter()
                    .filter(|n| n.as_str() > victim.as_str())
                    .max();
            }
            if replacement.is_some() {
                break;
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "the next slot never replaced the Running backup `{victim}` \
                 (victim still in flight: {})",
                !victim_going
            );
            tokio::time::sleep(INVARIANT_POLL).await;
        }
        let replacement = replacement.expect("the loop only breaks with a replacement");

        // 3. SUSPEND immediately, so the slot after this one cannot replace the
        //    replacement in turn — every run takes `REPLACE_DELAY`, so an
        //    unsuspended schedule would cancel each new run forever and nothing
        //    would ever reach `Succeeded`. There is a full slot interval of
        //    headroom: the replacement was detected within a poll of the fire.
        schedules
            .patch(
                SCHEDULE,
                &PatchParams::default(),
                &Patch::Merge(serde_json::json!({
                    "spec": { "schedule": { "suspend": true } }
                })),
            )
            .await?;

        // 4. The victim's mover Job is gone — the run was STOPPED, not merely
        //    forgotten. (The Job carries the same name as its Snapshot.)
        wait_until(
            &format!("the replaced run's mover Job ({victim}) is deleted"),
            Duration::from_secs(180),
            INVARIANT_POLL,
            || async { Ok(jobs.get_opt(&victim).await?.is_none().then_some(())) },
        )
        .await?;

        // 5. The victim's CR disappears ENTIRELY, WHILE the decoy wave is still
        //    held on this very repository. That pairing is the whole exemption
        //    proof: unstamped, the victim would take `plan_external(Delete,
        //    Held)` → `HoldSnapshotDeletion`, keep its finalizer, and sit here
        //    terminating with `DeletionHeld=True` forever.
        let mut gone = false;
        let deadline = Instant::now() + Duration::from_secs(180);
        while !gone {
            if let Ok(held) =
                condition_status_checked(&repos, REPO, MASS_DELETION_HELD_CONDITION).await
            {
                anyhow::ensure!(
                    held.as_deref() == Some("True"),
                    "the decoy wave must still be HELD while the victim drains — otherwise \
                     the victim merely outlived the breaker instead of being exempt from it"
                );
            }
            match backups.get_opt(&victim).await? {
                None => gone = true,
                Some(_) => {
                    anyhow::ensure!(
                        condition_status(&backups, &victim, DELETION_HELD_CONDITION)
                            .await
                            .as_deref()
                            != Some("True"),
                        "the replaced run's deletion must never be HELD: `Replace` stamps \
                         `pruned-by: replaced-run`, which is breaker-exempt"
                    );
                }
            }
            anyhow::ensure!(
                gone || Instant::now() < deadline,
                "the replaced run `{victim}` never finished terminating — its finalizer \
                 is stuck (a held deletion, or a mover teardown that never completed)"
            );
            if !gone {
                tokio::time::sleep(INVARIANT_POLL).await;
            }
        }

        // 6. The cancellation is VISIBLE: an Event on the schedule NAMING the run
        //    it cancelled, so an operator reading `kubectl describe` learns why a
        //    backup vanished mid-run instead of finding an unexplained gap.
        //
        //    The victim's name is part of the SELECTION, not just an assertion
        //    afterwards: the `e2e` profile retries in place, victim names are
        //    slot-stamped (fresh every attempt), and a stale Event from a
        //    previous attempt would otherwise be picked up and then fail the
        //    note check — turning a real pass into a spurious failure.
        let ev = wait_until(
            &format!("a {REPLACED_EVENT_REASON} Event names the cancelled run {victim}"),
            Duration::from_secs(180),
            INVARIANT_POLL,
            || async {
                find_event(&events, |e| {
                    e.reason.as_deref() == Some(REPLACED_EVENT_REASON)
                        && e.note.as_deref().is_some_and(|n| n.contains(&victim))
                        && e.regarding.as_ref().is_some_and(|r| {
                            r.kind.as_deref() == Some("SnapshotSchedule")
                                && r.name.as_deref() == Some(SCHEDULE)
                        })
                })
                .await
            },
        )
        .await?;
        anyhow::ensure!(
            ev.type_.as_deref() == Some("Normal"),
            "a planned cancellation is Normal, not a Warning: {:?}",
            ev.type_
        );

        Ok(replacement)
    })
    .await;

    // UNCONDITIONAL, before ANY `?` on the body's result — the
    // `set_global_job_cap` restore discipline, applied to this scenario's own two
    // cluster-visible mutations. A body failure before step 3 would otherwise
    // leave BOTH of them live: an unsuspended `* * * * *` `Replace` schedule that
    // keeps minting slow mover Jobs (which
    // `the_env_backstop_serializes_across_repositories` then has to share its
    // cluster-wide pool of 1 with, so that scenario fails for a reason that has
    // nothing to do with it), and an armed threshold-1 breaker that holds every
    // later external delete on this repository. Suspend rather than delete: the
    // assertions below still need the schedule's status.
    let suspended = schedules
        .patch(
            SCHEDULE,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({ "spec": { "schedule": { "suspend": true } } })),
        )
        .await;
    let disarmed = set_deletion_threshold(&repos, REPO, 0).await;

    // Asserted OUTSIDE the slow window, like the other scenarios here, so a
    // fixture-restore failure can never be mistaken for a backup fault. The
    // schedule is suspended by now, so nothing new fires while we wait.
    let replacement = result?;
    suspended?;
    disarmed?;
    assert_real_snapshot(&backups, &replacement).await?;

    // The schedule's own bookkeeping advanced to the slot that did the
    // replacing. `lastSchedule.snapshotRef` names the child, and `at` is that
    // child's slot — the Snapshot's name is `<schedule>-<YYYYmmddHHMMSS>` of the
    // slot, so the two must agree digit for digit.
    let slot_stamp = replacement
        .strip_prefix(&format!("{SCHEDULE}-"))
        .expect("a scheduled child is named <schedule>-<slot stamp>")
        .to_string();
    let last = wait_until(
        "status.lastSchedule names the replacement slot",
        Duration::from_secs(180),
        INVARIANT_POLL,
        || async {
            let s = status_json(&schedules, SCHEDULE).await;
            let named = s["lastSchedule"]["snapshotRef"]["name"].as_str() == Some(&replacement);
            Ok(named.then(|| s["lastSchedule"].clone()))
        },
    )
    .await?;
    let at = last["at"].as_str().unwrap_or_default();
    let at = chrono::DateTime::parse_from_rfc3339(at)
        .unwrap_or_else(|e| panic!("lastSchedule.at must be RFC3339, got {at:?}: {e}"))
        .with_timezone(&chrono::Utc);
    anyhow::ensure!(
        at.format("%Y%m%d%H%M%S").to_string() == slot_stamp,
        "lastSchedule.at ({at}) must be the slot the replacement child is named for \
         ({slot_stamp})"
    );
    // `lastSuccessfulSchedule` has no writer in this build; assert only that if
    // one ever appears it is not AHEAD of the last fire (a lenient sanity bound
    // that a future writer would still satisfy).
    let st = status_json(&schedules, SCHEDULE).await;
    if let Some(s) = st["lastSuccessfulSchedule"]["at"].as_str() {
        let s = chrono::DateTime::parse_from_rfc3339(s)
            .unwrap_or_else(|e| panic!("lastSuccessfulSchedule.at must be RFC3339: {e}"))
            .with_timezone(&chrono::Utc);
        anyhow::ensure!(
            s <= at,
            "lastSuccessfulSchedule ({s}) cannot be later than lastSchedule ({at})"
        );
    }

    // RELEASE the wave. The breaker was already disarmed unconditionally above,
    // which drops `unacked_pending >= threshold` and lets the held decoys drain
    // on their own (`repo_mass_deletion_condition` is `held: false` whenever the
    // threshold is `0`) — no `allow-mass-deletion` ack needed. Wait for it, so
    // cleanup does not race a still-terminating wave.
    let _ = wait_until(
        "the released decoy wave drains once the breaker is disarmed",
        Duration::from_secs(300),
        INVARIANT_POLL,
        || async {
            for name in DECOYS {
                if backups.get_opt(name).await?.is_some() {
                    return Ok(None);
                }
            }
            Ok(Some(()))
        },
    )
    .await;

    let _ = schedules.delete(SCHEDULE, &DeleteParams::default()).await;
    let leftovers = schedule_children(&backups, SCHEDULE)
        .await
        .unwrap_or_default();
    let mut leftovers: Vec<&str> = leftovers.iter().map(String::as_str).collect();
    leftovers.extend(DECOYS);
    cleanup(&client, &[REPO], &[POLICY, DECOY_POLICY], &leftovers).await;
    Ok(())
}
