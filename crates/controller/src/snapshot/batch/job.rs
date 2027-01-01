//! The batch Job's shape: its member cap and argv byte budget, its timings and
//! limits, the oldest-first / byte-budget member selection, and its name.

use std::time::Duration;

use kopiur_api::common::RepositoryRef;

use super::{PendingMember, repo_label};

/// Cap on members in a single batch delete Job. The mover deletes a batch in
/// one bulk kopia call (one repository open), so a bigger batch is cheap; the
/// binding limit for realistic source paths is [`BATCH_ITEMS_BYTE_BUDGET`].
pub const MAX_BATCH_MEMBERS: usize = 1000;
/// Serialized-size budget for one batch's members (the work spec's `items`):
/// 80 KiB. The work spec rides a pod env var, and the Job builder refuses one
/// over [`kopiur_mover::jobs::MAX_WORK_SPEC_BYTES`] (100 KiB, under Linux's
/// 128 KiB `MAX_ARG_STRLEN`). The rest is headroom for the connect spec and
/// envelope. With long source paths this binds well before
/// [`MAX_BATCH_MEMBERS`].
pub const BATCH_ITEMS_BYTE_BUDGET: usize = 80 * 1024;
// At least 16 KiB of the work-spec cap must stay free for the connect spec and
// envelope around the items: checked at compile time.
const _: () =
    assert!(BATCH_ITEMS_BYTE_BUDGET + 16 * 1024 <= kopiur_mover::jobs::MAX_WORK_SPEC_BYTES);

/// The serialized size of one member as a work-spec item, plus its separator.
pub fn delete_item_bytes(m: &PendingMember) -> usize {
    let item = kopiur_mover::workspec::SnapshotDeleteItem {
        uid: Some(m.uid.clone()),
        snapshot_id: m.snapshot_id.clone(),
        anchor: m.anchor.clone(),
        owned_elsewhere: m.owned_elsewhere.clone(),
    };
    serde_json::to_vec(&item).map_or(usize::MAX, |v| v.len() + 1)
}

/// How long a burst of pending deletions is allowed to accumulate before it
/// fires (bounded latency vs. bounded batching — small bursts still coalesce).
pub const BATCH_QUIET_WINDOW: Duration = Duration::from_secs(10);

/// `activeDeadlineSeconds` of a snapshot-delete batch Job: 30 minutes. Batches
/// are single-flight per repository (`spec.concurrency.maxConcurrentDeleteJobs`,
/// default 1), so a Job that hangs blocks every later wave for its repository
/// until it ends. The blanket 48h mover deadline
/// ([`kopiur_mover::jobs::DEFAULT_JOB_ACTIVE_DEADLINE_SECONDS`]) would make that
/// two days. A healthy batch is one listing plus one bulk `kopia snapshot
/// delete` and finishes in seconds to minutes. A Job that hits this deadline
/// fails, and its members re-fire in a fresh wave after the failed-Job backoff.
pub const BATCH_DELETE_DEADLINE_SECONDS: i64 = 30 * 60;

/// The [`JobLimits`](kopiur_mover::jobs::JobLimits) of a snapshot-delete batch
/// Job: the short [`BATCH_DELETE_DEADLINE_SECONDS`], and NO
/// `ttlSecondsAfterFinished` because reaping is explicit (the dispatcher and
/// sweep own it), so a member reconcile can always observe the terminal Job.
pub fn batch_job_limits() -> kopiur_mover::jobs::JobLimits {
    kopiur_mover::jobs::JobLimits {
        active_deadline_seconds: Some(BATCH_DELETE_DEADLINE_SECONDS),
        ttl_seconds_after_finished: None,
        ..kopiur_mover::jobs::JobLimits::default()
    }
}

pub(super) fn oldest_first_truncated(fireable: &[PendingMember], max: usize) -> Vec<PendingMember> {
    let mut sorted: Vec<PendingMember> = fireable.to_vec();
    // UID tiebreak on equal `deletionTimestamp`s: two Snapshots deleted in the
    // same wall-clock second must truncate the SAME way on every reconcile, or
    // the deterministic batch name (`batch_job_name`) would flap between waves
    // and defeat the 409 single-flight dedup.
    sorted.sort_by(|a, b| {
        a.deletion_timestamp
            .cmp(&b.deletion_timestamp)
            .then_with(|| a.uid.cmp(&b.uid))
    });
    sorted.truncate(max);
    within_byte_budget(sorted)
}

/// The longest oldest-first prefix whose serialized items fit
/// [`BATCH_ITEMS_BYTE_BUDGET`], and always at least one member: an oversized
/// member fires alone (and the Job builder names the problem) rather than
/// wedging the whole queue behind it. A prefix of an already-deterministic
/// order, so the wave (and its Job name) is stable across reconciles.
fn within_byte_budget(mut sorted: Vec<PendingMember>) -> Vec<PendingMember> {
    let mut used = 0usize;
    let fit = sorted
        .iter()
        .take_while(|m| {
            used = used.saturating_add(delete_item_bytes(m));
            used <= BATCH_ITEMS_BYTE_BUDGET
        })
        .count();
    sorted.truncate(fit.max(1));
    sorted
}

/// Deterministic name: same member set (sorted UIDs) => same name. Joins the
/// sorted UIDs with `-` (DNS-safe regardless of UID shape) and lets
/// [`crate::naming::capped_job_name`] cap+hash — its internal hash is 64-bit
/// FNV-1a, avoiding the 32-bit `short_hash` collision risk for a set-identity
/// name. At most 57 characters, so Kubernetes 1.37's `<job>-pgt-0` pod-group
/// template stays a valid name (#547; this was `capped_name`'s 62-63 before).
///
/// Changing the scheme is upgrade-safe: the name is only the 409 single-flight
/// dedup key and the admission-ledger key. An in-flight Job created under the
/// old name is still found (LIST by [`crate::consts::DELETE_REPO_LABEL`]) and
/// still covers its members (the delete-members annotation), so it is never
/// re-fired.
///
/// PRECONDITION: `members` is non-empty. The only caller passes a
/// [`BatchFire::Fire`](super::BatchFire::Fire) payload, which [`batch_fire_decision`](super::batch_fire_decision) only ever produces
/// non-empty — an empty set would collapse to a repo-only name SHARED across
/// waves, breaking single-flight.
pub fn batch_job_name(repo: &RepositoryRef, members: &[PendingMember]) -> String {
    debug_assert!(
        !members.is_empty(),
        "batch_job_name requires a non-empty member set (Fire is non-empty by construction)"
    );
    let mut uids: Vec<&str> = members.iter().map(|m| m.uid.as_str()).collect();
    uids.sort_unstable();
    let full = format!("snapdel-{}-{}", repo_label(repo), uids.join("-"));
    crate::naming::capped_job_name(&full)
}
