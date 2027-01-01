//! Snapshot deletion: the legacy single delete and the batched delete
//! (one listing, bulk `kopia snapshot delete` per chunk).

pub(crate) mod server;

use kopiur_api::backend::ServerLogin;
use kopiur_kopia::{KopiaError, Route, WriteSession};
use tracing::{error, info, warn};

use kopiur_mover::batch_delete::{
    BatchDeletePlan, BatchDeleteResult, DeleteOutcome, anchor_self_heal_allowed, plan_batch_delete,
};
use kopiur_mover::error::{KopiaOp, MoverError, Result};
use kopiur_mover::workspec::{
    MoverWorkSpec, RepositoryConnect, SnapshotAnchor, SnapshotDeleteBatchOp,
};

use crate::flow::connect::FlowRoute;
use crate::flow::delete::server::ServerBatch;
use crate::flow::heal::live_id_for_heal;
use crate::flow::result_configmap::{Write, read_result_configmap, write_result_configmap};

/// Delete one snapshot by id, self-healing a stale recorded id via its stable
/// anchor, for the legacy single [`Operation::SnapshotDelete`] arm only. The
/// [`Operation::SnapshotDeleteBatch`] path ([`delete_batch`]) plans its own
/// self-heal against one listing ([`plan_batch_delete`]) behind the SAME gate,
/// [`anchor_self_heal_allowed`], so the data-loss rule lives in one place.
///
/// kopia's [`WriteSession::snapshot_delete`] is idempotent (a "no snapshots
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
pub(crate) async fn delete_one<R: FlowRoute>(
    client: &WriteSession<R>,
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

/// What a batch delete needs beyond its members.
pub(crate) enum BatchScope<'a> {
    /// The listing shows everything, so a member it does not have is gone.
    Storage,
    /// A kopia server shows `login` only what its access rules allow, and refuses
    /// deletes. See [`server`].
    Server {
        /// The run's login, which owns the snapshots recorded under it.
        login: &'a ServerLogin,
        /// What an earlier attempt of the same Job reported.
        prior: Option<BatchDeleteResult>,
    },
}

/// Delete a [`SnapshotDeleteBatchOp`] with ONE repository listing and one
/// bulk `kopia snapshot delete` per [`SNAPSHOT_DELETE_CHUNK`] (issue #477: one
/// process per member re-opened the repository and reloaded its full index
/// every time). [`plan_batch_delete`] partitions the members against the
/// listing first, because one absent id aborts kopia's all-or-nothing
/// multi-id delete.
///
/// attempt-all-then-fail is preserved: every chunk is attempted, and the
/// result says what became of each MEMBER. On storage a retry of the whole batch
/// monotonically shrinks what is left: kopia's delete is idempotent, and every retry
/// re-plans against a fresh listing, in which a deleted member costs nothing. A
/// listing failure fails the Job outright, and the controller's backoff retries it.
/// Fanning out one more repository open per member against a repository that just
/// failed to open is the thundering herd this replaces.
///
/// `publish` gets the result, on a server also every intermediate one. There one has to
/// get through before each bulk delete.
pub(crate) async fn delete_batch<R: Route>(
    client: &WriteSession<R>,
    op: &SnapshotDeleteBatchOp,
    scope: BatchScope<'_>,
    publish: &impl AsyncFn(&BatchDeleteResult, Write) -> Result<()>,
) -> Result<BatchDeleteResult> {
    let listing = client
        .snapshot_list_all_with_incomplete()
        .await
        .map_err(|source| MoverError::Kopia {
            op: KopiaOp::BatchDeleteSnapshotList,
            source,
        })?;
    let plan = plan_batch_delete(&op.items, &listing);
    log_batch_plan(op, &plan);
    let result = match scope {
        BatchScope::Storage => delete_planned(client, op, &plan).await,
        BatchScope::Server { login, prior } => {
            let prior = prior.as_ref();
            let batch = ServerBatch::new(&op.items, &plan, &listing, login, prior);
            batch.run(client, publish).await?
        }
    };
    if let Err(e) = publish(&result, Write::Lasting).await {
        error!(
            error = %e,
            "could not write the batch delete result, so the controller only sees whether the \
             whole batch succeeded. Fix: check the mover's ConfigMap RBAC"
        );
    }
    Ok(result)
}

/// Carry out `plan` on storage.
async fn delete_planned<R: Route>(
    client: &WriteSession<R>,
    op: &SnapshotDeleteBatchOp,
    plan: &BatchDeletePlan,
) -> BatchDeleteResult {
    let mut outcomes = vec![DeleteOutcome::Gone; op.items.len()];
    for (ids, members) in plan
        .ids
        .chunks(SNAPSHOT_DELETE_CHUNK)
        .zip(plan.members_of.chunks(SNAPSHOT_DELETE_CHUNK))
    {
        for (outcome, served) in delete_chunk(client, ids).await.into_iter().zip(members) {
            for &member in served {
                // A healed member can need two deletes; the less settled one counts.
                outcomes[member] = outcomes[member].clone().max(outcome.clone());
            }
        }
    }
    BatchDeleteResult::new(&op.items, outcomes)
}

/// The [`BatchScope`] of this run. Fails when there may be an earlier result that could
/// not be read.
pub(crate) async fn batch_scope<'a>(
    spec: &'a MoverWorkSpec,
    result_configmap: Option<&str>,
) -> Result<BatchScope<'a>> {
    Ok(match &spec.repository {
        RepositoryConnect::Direct(_) => BatchScope::Storage,
        RepositoryConnect::Server(server) => BatchScope::Server {
            login: &server.login,
            prior: match result_configmap {
                Some(name) => read_result_configmap(name, &spec.target_ref.namespace).await?,
                None => None,
            },
        },
    })
}

/// Write `result` to the run's result `ConfigMap`, when it has one.
pub(crate) async fn publish_batch_result(
    spec: &MoverWorkSpec,
    result: &BatchDeleteResult,
    result_configmap: Option<&str>,
    write: Write,
) -> Result<()> {
    match result_configmap {
        Some(name) => write_result_configmap(name, &spec.target_ref.namespace, result, write).await,
        None => Ok(()),
    }
}

/// Delete one chunk in a single kopia call and return what became of each ID.
/// kopia committed nothing on a failed call, so:
/// - a RETRYABLE failure (the backend is struggling) fails the whole chunk,
///   leaving the retry to the controller's backoff instead of hammering the
///   repository once per id;
/// - any other failure (typically an id deleted between the listing and the
///   delete) deletes each id alone, attempting every one.
async fn delete_chunk<R: Route>(client: &WriteSession<R>, ids: &[String]) -> Vec<DeleteOutcome> {
    let err = match client.snapshot_delete_many(ids).await {
        Ok(()) => {
            info!(deleted = ids.len(), "batch snapshot delete committed");
            return vec![DeleteOutcome::Deleted; ids.len()];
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
        return vec![failed(&err); ids.len()];
    }
    warn!(
        ids = ids.len(),
        error = %err,
        "bulk snapshot delete failed; nothing was deleted. Retrying each id alone",
    );
    let mut outcomes = Vec::with_capacity(ids.len());
    for id in ids {
        outcomes.push(delete_alone(client, id).await);
    }
    outcomes
}

/// Delete one id and say what became of it.
async fn delete_alone<R: Route>(client: &WriteSession<R>, id: &str) -> DeleteOutcome {
    match client.snapshot_delete_many(&[id.to_string()]).await {
        Ok(()) => DeleteOutcome::Deleted,
        Err(e) if is_missing(&e) => DeleteOutcome::Gone,
        Err(e) => {
            warn!(id = %id, error = %e, "batch member delete failed; continuing");
            failed(&e)
        }
    }
}

/// Whether kopia said the snapshot does not exist. [`WriteSession::snapshot_delete`]
/// would report that as deleted.
fn is_missing(err: &KopiaError) -> bool {
    err.stderr_tail()
        .is_some_and(|stderr| stderr.contains("no snapshots matched"))
}

fn failed(err: &KopiaError) -> DeleteOutcome {
    DeleteOutcome::Failed {
        class: err.class().as_str().to_string(),
    }
}

/// The operator-facing log of a batch plan: what is already gone, which
/// stale ids were healed, and where the self-heal's data-loss gate held.
fn log_batch_plan(op: &SnapshotDeleteBatchOp, plan: &BatchDeletePlan) {
    info!(
        members = op.items.len(),
        to_delete = plan.ids.len(),
        not_listed = plan.already_absent.len(),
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
