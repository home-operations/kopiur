//! Snapshot deletion: the legacy single delete and the batched delete
//! (one listing, bulk `kopia snapshot delete` per chunk).

use kopiur_kopia::{KopiaClient, KopiaError};
use tracing::{info, warn};

use kopiur_mover::batch_delete::{BatchDeletePlan, anchor_self_heal_allowed, plan_batch_delete};
use kopiur_mover::error::{KopiaOp, MoverError, Result};
use kopiur_mover::status::StatusUpdate;
use kopiur_mover::workspec::{SnapshotAnchor, SnapshotDeleteBatchOp};

use crate::flow::heal::live_id_for_heal;

/// Delete one snapshot by id, self-healing a stale recorded id via its stable
/// anchor, for the legacy single [`Operation::SnapshotDelete`] arm only. The
/// [`Operation::SnapshotDeleteBatch`] path ([`delete_batch`]) plans its own
/// self-heal against one listing ([`plan_batch_delete`]) behind the SAME gate,
/// [`anchor_self_heal_allowed`], so the data-loss rule lives in one place.
///
/// kopia's [`KopiaClient::snapshot_delete`] is idempotent (a "no snapshots
/// matched" miss is tolerated), so a delete-by-id call against a STALE id
/// (kopia rewrites the manifest id on pin) silently no-ops — orphaning the
/// live pinned manifest under `deletionPolicy: Delete`. When the gate below is
/// open, the recorded id's live manifest is re-resolved from the snapshot's
/// stable source path (+ identity, + start time) and deleted too.
///
/// **Anchor-safety gate (data-loss fix, adversarial review):** the self-heal
/// runs through [`live_id_for_heal`], so it is attempted ONLY when the anchor
/// carries a PARSEABLE `start_time`. When the gate is closed, only the recorded
/// id is deleted; the self-heal is skipped and logged.
pub(crate) async fn delete_one(
    client: &KopiaClient,
    snapshot_id: &str,
    anchor: &SnapshotAnchor,
) -> std::result::Result<(), KopiaError> {
    client.snapshot_delete(snapshot_id).await?;
    if let Ok(live) = live_id_for_heal(client, anchor, snapshot_id, "delete").await {
        client.snapshot_delete(&live).await?;
    }
    Ok(())
}

/// Most manifest ids one `kopia snapshot delete` invocation carries. Each
/// chunk is its own all-or-nothing kopia transaction; 500 × a 32-char id is
/// far below any argv limit. A batch is at most a few hundred members, so this
/// is almost always one call.
const SNAPSHOT_DELETE_CHUNK: usize = 500;

/// Delete a [`SnapshotDeleteBatchOp`] with ONE repository listing and one
/// bulk `kopia snapshot delete` per [`SNAPSHOT_DELETE_CHUNK`] (issue #477: one
/// process per member re-opened the repository and reloaded its full index
/// every time). [`plan_batch_delete`] partitions the members against the
/// listing first, because one absent id aborts kopia's all-or-nothing
/// multi-id delete.
///
/// attempt-all-then-fail is preserved: every chunk is attempted, and the
/// result counts failed MEMBERS. kopia's delete is idempotent and every retry
/// re-plans against a fresh listing, so a retry of the whole batch
/// monotonically shrinks what is left. A listing failure fails the Job
/// outright, and the controller's backoff retries it. Fanning out one more
/// repository open per member against a repository that just failed to open
/// is the thundering herd this replaces.
pub(crate) async fn delete_batch(
    client: &KopiaClient,
    op: &SnapshotDeleteBatchOp,
) -> Result<StatusUpdate> {
    let listing = client
        .snapshot_list_all_with_incomplete()
        .await
        .map_err(|source| MoverError::Kopia {
            op: KopiaOp::BatchDeleteSnapshotList,
            source,
        })?;
    let plan = plan_batch_delete(&op.items, &listing);
    log_batch_plan(op, &plan);
    let mut failed: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    for (ids, members) in plan
        .ids
        .chunks(SNAPSHOT_DELETE_CHUNK)
        .zip(plan.members_of.chunks(SNAPSHOT_DELETE_CHUNK))
    {
        failed.extend(delete_chunk(client, ids, members).await);
    }
    if !failed.is_empty() {
        return Err(MoverError::BatchDeleteIncomplete {
            failed: failed.len(),
            total: op.items.len(),
        });
    }
    Ok(StatusUpdate::succeeded(chrono::Utc::now()))
}

/// Delete one chunk in a single kopia call and return the members it failed.
/// kopia committed nothing on a failed call, so:
/// - a RETRYABLE failure (the backend is struggling) fails the whole chunk,
///   leaving the retry to the controller's backoff instead of hammering the
///   repository once per id;
/// - any other failure (typically an id deleted between the listing and the
///   delete) retries each id alone with the idempotent single delete.
async fn delete_chunk(client: &KopiaClient, ids: &[String], members: &[Vec<usize>]) -> Vec<usize> {
    let err = match client.snapshot_delete_many(ids).await {
        Ok(()) => {
            info!(deleted = ids.len(), "batch snapshot delete committed");
            return Vec::new();
        }
        Err(e) => e,
    };
    if err.class().is_retryable() {
        warn!(
            ids = ids.len(),
            error = %err,
            "bulk snapshot delete failed with a retryable error; nothing was deleted, \
             failing the batch so it retries",
        );
        return members.iter().flatten().copied().collect();
    }
    warn!(
        ids = ids.len(),
        error = %err,
        "bulk snapshot delete failed; nothing was deleted. Retrying each id alone",
    );
    delete_each(client, ids, members).await
}

/// The non-retryable fallback: each id alone through the idempotent single
/// delete (an id that vanished since the listing is success), attempting every
/// id and returning the members whose delete really failed.
async fn delete_each(client: &KopiaClient, ids: &[String], members: &[Vec<usize>]) -> Vec<usize> {
    let mut failed = Vec::new();
    for (id, served) in ids.iter().zip(members) {
        if let Err(e) = client.snapshot_delete(id).await {
            warn!(id = %id, error = %e, "batch member delete failed; continuing");
            failed.extend(served);
        }
    }
    failed
}

/// The operator-facing log of a batch plan: what is already gone, which
/// stale ids were healed, and where the self-heal's data-loss gate held.
fn log_batch_plan(op: &SnapshotDeleteBatchOp, plan: &BatchDeletePlan) {
    info!(
        members = op.items.len(),
        to_delete = plan.ids.len(),
        already_absent = plan.already_absent.len(),
        "planned batch snapshot delete",
    );
    for h in &plan.healed {
        warn!(
            recorded = %h.recorded,
            live = %h.live,
            "recorded snapshot id was stale (changed by a pin); deleting the current id",
        );
    }
    for &m in &plan.already_absent {
        let item = &op.items[m];
        if !anchor_self_heal_allowed(&item.anchor) && !item.anchor.source_path.is_empty() {
            info!(
                snapshot_id = %item.snapshot_id,
                "anchor has no parseable start_time; not looking up a changed snapshot id, \
                 to avoid deleting an unrelated snapshot",
            );
        }
    }
    for h in &plan.owned_elsewhere {
        warn!(
            recorded = %h.recorded,
            live = %h.live,
            "recorded snapshot id is gone; the snapshot found for it belongs, or may belong, to \
             another Snapshot and is kept. If none records it, delete it with `kopia snapshot \
             delete <live id> --delete`",
        );
    }
}
