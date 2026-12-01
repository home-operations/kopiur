use super::*;

#[test]
fn replace_plan_truth_table() {
    // Nothing at all → fire normally, delete nothing.
    assert_eq!(replace_plan(&[], replace_slot()), ReplacePlan::Clear);

    // Only terminal children → nothing to replace.
    for terminal in [
        SnapshotPhase::Succeeded,
        SnapshotPhase::Failed,
        SnapshotPhase::Deleting,
        SnapshotPhase::Discovered,
        SnapshotPhase::Unchanged,
    ] {
        assert_eq!(
            replace_plan(
                &[run_in_phase("a", Some(terminal.clone()), false)],
                replace_slot()
            ),
            ReplacePlan::Clear,
            "{terminal:?}"
        );
    }

    // The unfinished set matches the concurrency gate's (`None`, Pending,
    // Running) and comes back SORTED, so a fire is deterministic however
    // the store/LIST ordered the rows.
    assert_eq!(
        replace_plan(
            &[
                run_in_phase("z-running", Some(SnapshotPhase::Running), false),
                run_in_phase("m-statusless", None, false),
                run_in_phase("done", Some(SnapshotPhase::Succeeded), false),
                run_in_phase("a-pending", Some(SnapshotPhase::Pending), false),
            ],
            replace_slot()
        ),
        ReplacePlan::Delete(vec![
            "a-pending".into(),
            "m-statusless".into(),
            "z-running".into()
        ])
    );

    // Rows already terminating are skipped: their finalizer is draining and
    // re-deleting them would only pad the Event.
    assert_eq!(
        replace_plan(
            &[
                run_in_phase("draining", Some(SnapshotPhase::Running), true),
                run_in_phase("live", Some(SnapshotPhase::Running), false),
            ],
            replace_slot()
        ),
        ReplacePlan::Delete(vec!["live".into()])
    );
    assert_eq!(
        replace_plan(
            &[run_in_phase("draining", Some(SnapshotPhase::Running), true)],
            replace_slot()
        ),
        ReplacePlan::Clear,
        "a lone terminating child leaves nothing to replace"
    );
}

/// **The silent-slot-loss regression.** `Replace` must never cancel the
/// child THIS slot just minted. Without the `slot` filter, a retried fire
/// (first attempt minted the child, then errored mid-fan-out or hit a 409 on
/// the status patch, leaving the pin un-advanced) re-enters with
/// `disposition == Fire`, sees its own brand-new `Pending` child as an
/// in-flight run, kills its mover Job and CR — after which
/// `slot_fire_blocked_by_terminating` skips the re-fire and the status patch
/// still records the slot as fired. Slot recorded, no backup. Once per retry.
#[test]
fn replace_plan_never_cancels_this_slots_own_children() {
    let slot = replace_slot();

    // A child minted AT the slot instant (the retry case) is not a previous
    // run: skipped entirely, so the plan is Clear and the re-fire's
    // server-side apply converges on it.
    assert_eq!(
        replace_plan(
            &[created_at("own", Some(SnapshotPhase::Pending), slot)],
            slot
        ),
        ReplacePlan::Clear,
        "the current slot's own child must never be a victim"
    );
    // Minted a moment AFTER the slot instant (the ordinary case — the fire
    // happens at `now >= slot`): still this slot's own.
    assert_eq!(
        replace_plan(
            &[created_at(
                "own",
                Some(SnapshotPhase::Running),
                slot + chrono::Duration::seconds(30)
            )],
            slot
        ),
        ReplacePlan::Clear
    );
    // One second BEFORE the slot is a previous slot's run — still replaced.
    assert_eq!(
        replace_plan(
            &[created_at(
                "prior",
                Some(SnapshotPhase::Running),
                slot - chrono::Duration::seconds(1)
            )],
            slot
        ),
        ReplacePlan::Delete(vec!["prior".into()])
    );
    // Mixed: only the prior-slot child is cancelled, and the fire proceeds.
    assert_eq!(
        replace_plan(
            &[
                created_at("own", Some(SnapshotPhase::Pending), slot),
                created_at(
                    "prior",
                    Some(SnapshotPhase::Running),
                    slot - chrono::Duration::hours(24)
                ),
            ],
            slot
        ),
        ReplacePlan::Delete(vec!["prior".into()])
    );
    // The own-slot filter runs BEFORE the phase match, so this slot's own
    // child can raise neither hold — a retry must not wedge on its own output.
    let mut own_unknown = created_at("own", Some(SnapshotPhase::Unknown("Odd".into())), slot);
    own_unknown.metadata.name = Some("own".into());
    assert_eq!(replace_plan(&[own_unknown], slot), ReplacePlan::Clear);
    let mut own_parked = parked_run("own", Some(SnapshotPhase::Pending));
    own_parked.metadata.creation_timestamp =
        Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::from_second(slot.timestamp()).unwrap(),
        ));
    assert_eq!(replace_plan(&[own_parked], slot), ReplacePlan::Clear);

    // Fail closed on an UNDATABLE row: it cannot be proven to belong to a
    // previous slot, and wrongly deleting a run is far worse than wrongly
    // degrading one slot to `Allow`.
    let mut undated = run_in_phase("undated", Some(SnapshotPhase::Running), false);
    undated.metadata.creation_timestamp = None;
    assert_eq!(
        replace_plan(&[undated], slot),
        ReplacePlan::Clear,
        "a child with no creationTimestamp must never be cancelled"
    );
}

#[test]
fn replace_plan_fails_closed_on_an_unreadable_child() {
    // An unreadable phase wins over known-unfinished siblings: Replace must
    // never DELETE what it cannot classify (the run may be live, written by
    // a newer operator), and it must not mint beside it either — so the
    // whole slot is handed to the same `ScheduleRunnable` gate `Forbid` uses.
    assert_eq!(
        replace_plan(
            &[
                run_in_phase("running-sibling", Some(SnapshotPhase::Running), false),
                run_in_phase(
                    "nightly-20260807",
                    Some(SnapshotPhase::Unknown("Quiescing".into())),
                    false,
                ),
                run_in_phase("pending-sibling", Some(SnapshotPhase::Pending), false),
            ],
            replace_slot()
        ),
        ReplacePlan::BlockedUnreadable(UnreadableRun {
            snapshot: "nightly-20260807".into(),
            phase: "Quiescing".into(),
        }),
        "an Unknown phase must beat known-unfinished children (fail closed)"
    );

    // Fail-closed outranks the parked hold too — the unreadable row is the
    // one that needs a human, and it names the same object `classify_active_runs`
    // names, so the two gates never disagree.
    assert_eq!(
        replace_plan(
            &[
                parked_run("parked", Some(SnapshotPhase::Pending)),
                run_in_phase(
                    "skewed",
                    Some(SnapshotPhase::Unknown("Quiescing".into())),
                    false
                ),
            ],
            replace_slot()
        ),
        ReplacePlan::BlockedUnreadable(UnreadableRun {
            snapshot: "skewed".into(),
            phase: "Quiescing".into(),
        })
    );

    // A TERMINATING unreadable row is skipped like any other terminating
    // row — it is not a blocker, so the live sibling is replaced normally.
    assert_eq!(
        replace_plan(
            &[
                run_in_phase(
                    "skewed",
                    Some(SnapshotPhase::Unknown("Quiescing".into())),
                    true
                ),
                run_in_phase("live", Some(SnapshotPhase::Running), false),
            ],
            replace_slot()
        ),
        ReplacePlan::Delete(vec!["live".into()])
    );
}

#[test]
fn replace_plan_holds_while_a_child_is_parked_behind_the_repository_cap() {
    // A parked child is QUEUED, not running. Deleting it frees no slot and
    // the replacement parks right behind it — a delete-mint-park livelock
    // that burns a CR per slot forever.
    assert_eq!(
        replace_plan(
            &[parked_run("queued", Some(SnapshotPhase::Pending))],
            replace_slot()
        ),
        ReplacePlan::HeldByParkedRun("queued".into())
    );

    // The audit-critical case: a parked child alongside a genuinely RUNNING
    // sibling still holds — nothing is deleted. Minting beside the queue is
    // exactly the pileup the repository cap exists to prevent.
    let plan = replace_plan(
        &[
            run_in_phase("running-sibling", Some(SnapshotPhase::Running), false),
            parked_run("queued", Some(SnapshotPhase::Pending)),
        ],
        replace_slot(),
    );
    assert_eq!(plan, ReplacePlan::HeldByParkedRun("queued".into()));
    assert!(
        !matches!(plan, ReplacePlan::Delete(_)),
        "a parked child must delete NOTHING, not even a running sibling"
    );

    // `True` (the healed state) is not parked, so the pool draining lets the
    // very next reconcile replace normally — the hold self-clears.
    let mut healed = parked_run("healed", Some(SnapshotPhase::Running));
    healed.status.as_mut().unwrap().conditions[0].status = "True".into();
    assert_eq!(
        replace_plan(&[healed], replace_slot()),
        ReplacePlan::Delete(vec!["healed".into()])
    );

    // A stale `False` on a FINISHED child must never hold the schedule: the
    // parked check is scoped to the unfinished, non-terminating set.
    assert_eq!(
        replace_plan(
            &[parked_run("stale", Some(SnapshotPhase::Succeeded))],
            replace_slot()
        ),
        ReplacePlan::Clear
    );
}
