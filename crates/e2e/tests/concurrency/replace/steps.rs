//! Phases of the Replace scenario, extracted so the scenario reads as its
//! numbered steps. Each helper issues exactly the calls, waits and assertions
//! the inline code did, in the same order.

use super::*;

/// TRIP the breaker: bulk-delete the decoys into a wave that must be HELD, then
/// prove it is held by the BREAKER on both the repository and a decoy.
///
/// Three of them against `threshold: 1` for the reason `mass_deletion`'s
/// scenarios use a margin — a delete whose reconcile beats the reflector's
/// view of its own deletionTimestamp could momentarily count zero pending and
/// slip through; the survivors still satisfy `1 >= 1`.
pub(super) async fn trip_breaker_with_decoys(
    repos: &Api<Repository>,
    backups: &Api<Snapshot>,
    repo: &str,
) -> anyhow::Result<()> {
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
    wait_condition(repos, repo, MASS_DELETION_HELD_CONDITION, "True")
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
    Ok(())
}

/// The schedule's own bookkeeping advanced to the slot that did the
/// replacing. `lastSchedule.snapshotRef` names the child, and `at` is that
/// child's slot — the Snapshot's name is `<schedule>-<YYYYmmddHHMMSS>` of the
/// slot, so the two must agree digit for digit.
pub(super) async fn assert_last_schedule_is_replacement(
    schedules: &Api<SnapshotSchedule>,
    schedule: &str,
    replacement: &str,
) -> anyhow::Result<()> {
    let slot_stamp = replacement
        .strip_prefix(&format!("{schedule}-"))
        .expect("a scheduled child is named <schedule>-<slot stamp>")
        .to_string();
    let last = wait_until(
        "status.lastSchedule names the replacement slot",
        Duration::from_secs(180),
        INVARIANT_POLL,
        || async {
            let s = status_json(schedules, schedule).await;
            let named = s["lastSchedule"]["snapshotRef"]["name"].as_str() == Some(replacement);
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
    let st = status_json(schedules, schedule).await;
    if let Some(s) = st["lastSuccessfulSchedule"]["at"].as_str() {
        let s = chrono::DateTime::parse_from_rfc3339(s)
            .unwrap_or_else(|e| panic!("lastSuccessfulSchedule.at must be RFC3339: {e}"))
            .with_timezone(&chrono::Utc);
        anyhow::ensure!(
            s <= at,
            "lastSuccessfulSchedule ({s}) cannot be later than lastSchedule ({at})"
        );
    }
    Ok(())
}
