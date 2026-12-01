//! Constants and fixtures only the Replace scenario uses: the decoy history, the
//! breaker threshold, the Event lookup and the per-attempt reset.

use super::*;

// --- 5. concurrencyPolicy: Replace cancels the in-flight run --------------------

pub(super) const REPLACE_SUBPATH: &str = "conc-replace";

/// The label a `SnapshotSchedule` stamps on every `Snapshot` it produces.
/// Spelled as a literal for the same reason [`MAX_CONCURRENT_JOBS_ENV`] is: the
/// e2e crate does not depend on the controller, so a rename there must fail an
/// e2e run loudly rather than silently select nothing.
pub(super) const SCHEDULE_LABEL: &str = "kopiur.home-operations.com/schedule";

/// The `Repository` condition the mass-deletion breaker raises once pending
/// EXTERNAL destructive `Snapshot` deletions reach `deletionProtection.threshold`.
pub(super) const MASS_DELETION_HELD_CONDITION: &str = "MassDeletionHeld";

/// The per-`Snapshot` condition a HELD deletion carries while it waits for an
/// acknowledgement.
pub(super) const DELETION_HELD_CONDITION: &str = "DeletionHeld";

/// The `reason` on [`DELETION_HELD_CONDITION`] when the breaker is what is
/// holding (as opposed to any other future hold).
pub(super) const MASS_DELETION_BREAKER_REASON: &str = "MassDeletionBreaker";

/// The condition `Replace` raises when it HOLDS a slot instead of replacing —
/// the run it would cancel is itself parked behind the repository's mover-Job
/// pool cap, so cancelling it would free no capacity. This scenario deliberately
/// runs an UNCAPPED repository so that path is unreachable, and asserts the
/// condition never appears: a regression that routed the fire through the hold
/// would otherwise be free to masquerade as a pass.
pub(super) const REPLACEMENT_HELD_CONDITION: &str = "ReplacementHeld";

/// The `Event` reason `Replace` publishes on the schedule when it cancels runs.
pub(super) const REPLACED_EVENT_REASON: &str = "ReplacedActiveRun";

/// How long a backup mover holds its slot in the Replace scenario.
///
/// The whole scenario turns on ONE inequality: the run observed `Running` cannot
/// possibly finish before the next cron slot arrives. An every-minute cron is
/// the finest grain there is, so slots are 60s apart, and the worst case is
/// observing the run at the very instant its mover started — anything over 60s
/// makes the replacement inevitable rather than lucky. 150s leaves ~90s of
/// margin for a loaded kind node, and is deliberately not "sleep and hope":
/// nothing here waits out a duration, the margin only guarantees that the state
/// the waits poll for actually comes to exist.
pub(super) const REPLACE_DELAY: Duration = Duration::from_secs(150);

/// The three `Snapshot`s whose bulk deletion TRIPS the mass-deletion breaker for
/// the Replace scenario's repository, so the victim's exemption is measured
/// against a breaker that is demonstrably firing rather than one that could
/// never have fired. See the scenario's doc comment for why a `Replace` victim
/// cannot trip it itself.
pub(super) const DECOYS: [&str; 3] = [
    "e2e-conc-repl-decoy-1",
    "e2e-conc-repl-decoy-2",
    "e2e-conc-repl-decoy-3",
];

/// Names of this schedule's produced `Snapshot` children, by the label the
/// schedule stamps (not a name prefix — the label is the population the
/// controller's own concurrency gate reads).
pub(super) async fn schedule_children(
    backups: &Api<Snapshot>,
    schedule: &str,
) -> Result<Vec<String>, kube::Error> {
    let lp = ListParams::default().labels(&format!("{SCHEDULE_LABEL}={schedule}"));
    Ok(backups
        .list(&lp)
        .await?
        .items
        .into_iter()
        .filter_map(|s| s.metadata.name)
        .collect())
}

/// Page the namespace's `Event`s in bounded chunks and return the first one
/// matching `pred`.
///
/// Bounded rather than one unbounded LIST because this runs on every poll and
/// the e2e namespace accumulates Events for the whole shard. Paged rather than
/// simply capped so a busy namespace cannot push the Event we need off the end
/// of the first page and turn a real pass into a timeout. No field selector:
/// which fields `events.k8s.io/v1` makes selectable is version-dependent, and an
/// unsupported one is a 400 that `wait_until` would swallow as "not ready yet"
/// — a silent full-timeout failure.
pub(super) async fn find_event<P>(
    events: &Api<Event>,
    mut pred: P,
) -> Result<Option<Event>, kube::Error>
where
    P: FnMut(&Event) -> bool,
{
    let mut token: Option<String> = None;
    loop {
        let mut lp = ListParams::default().limit(EVENT_PAGE_SIZE);
        if let Some(t) = &token {
            lp = lp.continue_token(t);
        }
        let page = events.list(&lp).await?;
        if let Some(found) = page.items.into_iter().find(&mut pred) {
            return Ok(Some(found));
        }
        match page.metadata.continue_.filter(|c| !c.is_empty()) {
            Some(c) => token = Some(c),
            None => return Ok(None),
        }
    }
}

/// Per-request Event page size for [`find_event`].
pub(super) const EVENT_PAGE_SIZE: u32 = 500;

/// Set the repository's mass-deletion breaker threshold and verify it LANDED.
///
/// Read-back for the same reason `ensure_capped_repo` reads its cap back: a
/// pruned or mis-shaped field would leave the breaker at its default of 10,
/// where the decoy wave below could not trip it — and the scenario's exemption
/// proof would degrade back into proving nothing.
pub(super) async fn set_deletion_threshold(
    repos: &Api<Repository>,
    name: &str,
    threshold: u32,
) -> anyhow::Result<()> {
    repos
        .patch(
            name,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "spec": { "deletionProtection": { "threshold": threshold } }
            })),
        )
        .await?;
    let got = repos
        .get(name)
        .await?
        .spec
        .deletion_protection
        .as_ref()
        .and_then(|d| d.threshold);
    anyhow::ensure!(
        got == Some(threshold),
        "spec.deletionProtection.threshold must land on {name} as {threshold}, got {got:?}"
    );
    Ok(())
}

/// Delete `schedule`, every `Snapshot` it produced, and the named `decoys`, then
/// wait until all of them are gone.
///
/// The `e2e` nextest profile retries a failed test IN PLACE, and a schedule left
/// behind by a failed attempt is left SUSPENDED by this scenario's own body — a
/// retry that merely tolerated `AlreadyExists` would then wait forever for a
/// slot that can never fire. So the schedule is reset rather than reused, and the
/// decoys are re-seeded fresh (a leftover decoy still terminating from a previous
/// attempt would keep the wave held and desynchronize this attempt's arming).
///
/// The caller MUST disarm the breaker first (threshold `0`): these are EXTERNAL
/// destructive deletes, which are exactly what an armed breaker holds.
pub(super) async fn reset_replace_fixtures(
    schedules: &Api<SnapshotSchedule>,
    backups: &Api<Snapshot>,
    schedule: &str,
    decoys: &[&str],
) -> anyhow::Result<()> {
    let _ = schedules.delete(schedule, &DeleteParams::default()).await;
    for name in schedule_children(backups, schedule).await? {
        let _ = backups.delete(&name, &DeleteParams::default()).await;
    }
    for name in decoys {
        let _ = backups.delete(name, &DeleteParams::default()).await;
    }
    wait_until(
        &format!("leftovers of {schedule} (and its decoys) are gone"),
        Duration::from_secs(300),
        INVARIANT_POLL,
        || async {
            if schedules.get_opt(schedule).await?.is_some() {
                return Ok(None);
            }
            if !schedule_children(backups, schedule).await?.is_empty() {
                return Ok(None);
            }
            for name in decoys {
                if backups.get_opt(name).await?.is_some() {
                    return Ok(None);
                }
            }
            Ok(Some(()))
        },
    )
    .await
}
