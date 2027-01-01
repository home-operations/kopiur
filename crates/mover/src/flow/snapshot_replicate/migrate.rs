//! Steps 5–9 of the snapshot-replication flow: enumerate + select + migrate +
//! post-verify, then copy-CR reconciliation and pruning.

use kopiur_kopia::{DirectClient, DirectReadClient, MigrateSources, SnapshotMigrateOptions};
use tracing::{info, warn};

use kopiur_mover::error::{MoverError, ReplicationError, Result};
use kopiur_mover::replicate as srepl;
use kopiur_mover::status::{
    SnapshotReplicationRunStats, kube_client, patch_target_status,
    snapshot_replicate_no_match_message, snapshot_replicate_ok_body,
};
use kopiur_mover::workspec::{MoverWorkSpec, SnapshotReplicateOp};

use crate::flow::snapshot_replicate::{SreplPaths, srepl_terminal, srepl_terminal_kopia};

/// Everything steps 5–7 computed that the rest of the flow consumes.
pub(crate) struct SreplRunData {
    pub(crate) source_list: Vec<kopiur_kopia::SnapshotListEntry>,
    pub(crate) selected: std::collections::BTreeSet<srepl::IdentityTriple>,
    pub(crate) dest_after: Vec<kopiur_kopia::SnapshotListEntry>,
    pub(crate) missing: Vec<srepl::SnapKey>,
    pub(crate) expected_len: usize,
    pub(crate) report: kopiur_kopia::MigrateReport,
    /// The damaged copies whose original the source still has.
    pub(crate) damaged: Vec<srepl::DamagedCopy>,
    /// What to do with copy CRs whose snapshot is not in `dest_after`.
    pub(crate) lost: srepl::LostCopies,
    pub(crate) stats: SnapshotReplicationRunStats,
}

/// Name (up to 10) incomplete source manifests the run skipped, with the fix.
/// A `warn!`, not a failure: the skip is correct, but the checkpoint is an
/// interrupted upload an operator usually wants to clean up.
fn warn_incomplete_skipped(skipped: &[&kopiur_kopia::SnapshotListEntry]) {
    if skipped.is_empty() {
        return;
    }
    let sample = skipped
        .iter()
        .take(10)
        .map(|e| {
            format!(
                "{}@{} ({}, id {})",
                e.source.identity(),
                e.start_time.to_rfc3339(),
                e.incomplete_reason().unwrap_or_default(),
                e.id
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    warn!(
        count = skipped.len(),
        %sample,
        "skipping incomplete source snapshot(s) left by interrupted backups; once confirmed \
         abandoned, remove each with `kopia snapshot delete <id> --delete` on the source \
         repository"
    );
}

/// Whether copy CRs may be removed because their snapshot is gone: only if this
/// is the very repository the operator recorded. Connected to another one, say
/// through a wrong prefix or mount, every copy looks lost, and removing the CRs
/// would leave the real copies without owner once the destination is back.
async fn lost_copies_action(op: &SnapshotReplicateOp, dest: &DirectClient) -> srepl::LostCopies {
    let recorded = op.destination_repository.unique_id.as_deref();
    match (recorded, dest.repository_status().await) {
        (Some(recorded), Ok(status)) if status.unique_id_hex == recorded => {
            srepl::LostCopies::Remove
        }
        (recorded, Ok(status)) => {
            warn!(
                recorded = recorded.unwrap_or("none"),
                connected = %status.unique_id_hex,
                "the destination is not the repository recorded in its status.uniqueId; keeping \
                 copy Snapshots even if their kopia snapshot is missing"
            );
            srepl::LostCopies::Keep
        }
        (_, Err(error)) => {
            warn!(
                %error,
                "could not confirm which repository the destination is; keeping copy Snapshots \
                 even if their kopia snapshot is missing"
            );
            srepl::LostCopies::Keep
        }
    }
}

/// PATCH the ok body of a run that found nothing to copy.
///
/// Copies of earlier runs are still there, and what they lack they still lack, so the
/// damage their CRs remember is counted here too.
async fn report_no_match(
    spec: &MoverWorkSpec,
    op: &SnapshotReplicateOp,
    dest: &[kopiur_kopia::SnapshotListEntry],
    incomplete_skipped: usize,
) -> Result<()> {
    let damaged = match remembered_damage(spec, op, dest).await {
        Ok(d) => d,
        Err(e) => return srepl_terminal(&spec.target_ref, e, None).await,
    };
    srepl::warn_damaged(&damaged);
    let stats = SnapshotReplicationRunStats {
        damaged_copies: damaged.len(),
        incomplete_skipped,
        ..Default::default()
    };
    let message = snapshot_replicate_no_match_message(&stats);
    patch_target_status(
        &spec.target_ref,
        &snapshot_replicate_ok_body(
            op.destination.kind_str(),
            &chrono::Utc::now(),
            &stats,
            "NoIdentitiesMatched",
            &message,
        ),
    )
    .await;
    info!("{message}");
    Ok(())
}

/// The damaged copies that this replication's copy CRs remember.
async fn remembered_damage(
    spec: &MoverWorkSpec,
    op: &SnapshotReplicateOp,
    dest: &[kopiur_kopia::SnapshotListEntry],
) -> Result<Vec<srepl::DamagedCopy>> {
    let api = kube::Api::namespaced(kube_client().await?, &spec.target_ref.namespace);
    let uid = &op.destination_repository.uid;
    srepl::remembered_damage(&api, &spec.target_ref.name, uid, dest)
        .await
        .map_err(|e| cr_list_error("counting damaged copies", e))
}

/// Steps 5–7 of the replicate flow: enumerate the source (`snapshot list
/// --all` — foreign identities too; incomplete checkpoints ARE listed — kopia's
/// `--incomplete` filters only text output — so the kernels exclude them and
/// the run reports them as `incompleteSkipped`), select identities, run the
/// migrate (`--all` when unfiltered, else one `--sources` per selected
/// triple), then the mandatory post-verify (kopia exits 0 even when a
/// per-source migration failed, so the dest listing is the real success
/// signal). Returns `None` after patching the ok body when nothing matched;
/// PATCHes the terminal failed body on any error.
pub(crate) async fn srepl_migrate_and_verify(
    spec: &MoverWorkSpec,
    op: &SnapshotReplicateOp,
    source_client: &DirectReadClient,
    dest_client: &DirectClient,
    paths: &SreplPaths,
) -> Result<Option<SreplRunData>> {
    use kopiur_mover::error::KopiaOp as Op;

    // Unfiltered on purpose: the kernels skip incomplete manifests themselves,
    // and the run reports what it skipped (issue #477).
    let source_list = match source_client.snapshot_list_all_with_incomplete().await {
        Ok(l) => l,
        Err(e) => {
            srepl_terminal_kopia(&spec.target_ref, Op::SourceSnapshotList, e).await?;
            unreachable!("srepl_terminal_kopia always errors");
        }
    };
    let selected = srepl::select_identities(&op.include, &op.exclude, &source_list);
    let incomplete_skipped = srepl::incomplete_skipped(&op.include, &op.exclude, &source_list);
    warn_incomplete_skipped(&incomplete_skipped);
    let dest_before = match dest_client.snapshot_list_all().await {
        Ok(l) => l,
        Err(e) => {
            srepl_terminal_kopia(&spec.target_ref, Op::DestSnapshotList, e).await?;
            unreachable!("srepl_terminal_kopia always errors");
        }
    };
    if selected.is_empty() {
        report_no_match(spec, op, &dest_before, incomplete_skipped.len()).await?;
        return Ok(None);
    }
    let dest_before_keys = srepl::dest_keys(&dest_before, &selected);

    let (sources, scope) = if op.include.is_empty() && op.exclude.is_empty() {
        (
            srepl::sources_to_migrate(&selected),
            srepl::PolicyCopyScope::AllPolicies,
        )
    } else {
        (
            MigrateSources::List(selected.iter().map(srepl::triple_spec).collect()),
            srepl::PolicyCopyScope::SelectedIdentities,
        )
    };
    // Before the migrate, never after: kopia deletes with the destination's own
    // retention while it copies (#935).
    if let Err(e) = srepl::prepare_destination_policies(
        source_client,
        dest_client,
        op.policies,
        scope,
        &selected,
    )
    .await
    {
        srepl_terminal(&spec.target_ref, e, None).await?;
        unreachable!("srepl_terminal always errors");
    }
    let report = match dest_client
        .snapshot_migrate(&SnapshotMigrateOptions {
            source_config_path: paths.source_config.clone(),
            sources,
            latest_only: op.latest_only,
            parallel: op.parallel,
        })
        .await
    {
        Ok(report) => report,
        Err(e) => {
            srepl_terminal_kopia(&spec.target_ref, Op::SnapshotMigrate, e).await?;
            unreachable!("srepl_terminal_kopia always errors");
        }
    };

    let dest_after = match dest_client.snapshot_list_all().await {
        Ok(l) => l,
        Err(e) => {
            srepl_terminal_kopia(&spec.target_ref, Op::DestSnapshotList, e).await?;
            unreachable!("srepl_terminal_kopia always errors");
        }
    };
    let missing =
        srepl::missing_after_migrate(&source_list, &selected, &dest_after, op.latest_only);
    let damaged = srepl::damaged_copies(&source_list, &selected, &dest_after);
    let expected = srepl::expected_keys(&source_list, &selected, op.latest_only);
    let dest_after_keys = srepl::dest_keys(&dest_after, &selected);
    let stats = SnapshotReplicationRunStats {
        identities_selected: selected.len(),
        snapshots_copied: dest_after_keys.difference(&dest_before_keys).count(),
        already_present: expected.intersection(&dest_before_keys).count(),
        failed: missing.len(),
        pruned: 0,
        stale_copies_removed: 0,
        damaged_copies: damaged.len(),
        incomplete_skipped: incomplete_skipped.len(),
    };
    let expected_len = expected.len();
    Ok(Some(SreplRunData {
        source_list,
        selected,
        dest_after,
        missing,
        expected_len,
        report,
        damaged,
        lost: lost_copies_action(op, dest_client).await,
        stats,
    }))
}

/// Steps 8–9 of the replicate flow: copy-CR reconciliation, removal of copy CRs
/// whose snapshot is gone, and pruning per the carried mode, then the run's
/// verdict. Every failure PATCHes the terminal failed body with the stats
/// gathered so far; callers just `?`.
///
/// All of it runs even when snapshots are missing:
///
/// - **CR reconciliation** covers the FULL correspondence set, so a mover that
///   died between migrate and CR creation heals on the next run, and what did
///   arrive gets its CRs immediately.
/// - **Pruning** used to wait for a complete run, so a replication that kept
///   failing never pruned and copies piled up (#935). It is safe on a partial
///   set. Retention keeps the newest N of each bucket, so adding the missing
///   copies could only push more rows out, never bring one back: whatever it
///   deletes now it would also delete with them present. `mirrorSource` compares
///   against the source's own listing, which a failed copy does not change (the
///   FULL key set, so narrowing the selection never deletes copies whose
///   snapshots still exist).
pub(crate) async fn srepl_sync_and_prune(
    spec: &MoverWorkSpec,
    op: &SnapshotReplicateOp,
    dest_client: &DirectClient,
    run: &mut SreplRunData,
) -> Result<()> {
    // Said now as well, for a run that fails before it gets to the remembered ones.
    srepl::warn_damaged(&run.damaged);
    let kube_client = match kube_client().await {
        Ok(c) => c,
        Err(err) => return srepl_terminal(&spec.target_ref, err, Some(&run.stats)).await,
    };
    let api: kube::Api<kopiur_api::snapshot::Snapshot> =
        kube::Api::namespaced(kube_client, &spec.target_ref.namespace);
    let correspondence =
        srepl::correspondence_set(&run.source_list, &run.selected, &run.dest_after);
    let sync = match srepl::reconcile_copy_crs(
        &api,
        &spec.target_ref.name,
        &spec.target_ref.namespace,
        &op.destination_repository,
        &op.source_repository,
        &correspondence,
    )
    .await
    {
        Ok(o) => o,
        Err(e) => {
            let err = cr_list_error("copy-CR reconciliation", e);
            return srepl_terminal(&spec.target_ref, err, Some(&run.stats)).await;
        }
    };
    info!(
        ensured = sync.ensured,
        failed = sync.failed,
        total = sync.total,
        "reconciled replicated copy Snapshot CRs"
    );

    let prune = srepl::prune_copy_crs(
        &api,
        &srepl::PruneRun {
            repl_name: &spec.target_ref.name,
            dest_repo_uid: &op.destination_repository.uid,
            pruning: &op.pruning,
            source_keys: &srepl::all_keys(&run.source_list),
            dest_listing: &run.dest_after,
            lost: run.lost,
        },
        async || dest_client.snapshot_list_all().await,
    )
    .await;
    match &prune {
        Ok(o) => {
            run.stats.pruned = o.pruned;
            run.stats.stale_copies_removed = o.stale_removed;
            let damaged = srepl::damage_left(&run.damaged, o);
            run.stats.damaged_copies = damaged.len();
            let remembered: Vec<_> = damaged
                .into_iter()
                .filter(|d| !run.damaged.contains(d))
                .collect();
            srepl::warn_damaged(&remembered);
            info!(
                pruned = o.pruned,
                stale_removed = o.stale_removed,
                failed = o.failed,
                "pruned replicated copy Snapshot CRs"
            );
        }
        // Logged here because a run that is incomplete as well reports that.
        Err(e) => warn!(error = %e, "could not list the copy Snapshot CRs to prune"),
    }

    match run_failure(run, sync, prune) {
        Some(err) => srepl_terminal(&spec.target_ref, err, Some(&run.stats)).await,
        None => Ok(()),
    }
}

fn cr_list_error(context: &'static str, e: kube::Error) -> MoverError {
    ReplicationError::ReplicationCrList {
        context,
        source: Box::new(e),
    }
    .into()
}

/// The failure to report for a run that got as far as pruning, most fundamental
/// first: data that did not arrive, then CRs that could not be written, then
/// pruning.
fn run_failure(
    run: &SreplRunData,
    sync: srepl::CopySyncOutcome,
    prune: std::result::Result<srepl::PruneOutcome, kube::Error>,
) -> Option<MoverError> {
    if !run.missing.is_empty() {
        return Some(
            ReplicationError::MigrateIncomplete {
                missing: run.missing.len(),
                expected: run.expected_len,
                sample: srepl::missing_sample(
                    &run.missing,
                    kopiur_mover::error::MISSING_SAMPLE_CAP,
                ),
                reported: kopiur_mover::error::migrate_problems(&run.report),
            }
            .into(),
        );
    }
    if sync.failed > 0 {
        return Some(
            ReplicationError::CopyCrSyncIncomplete {
                failed: sync.failed,
                total: sync.total,
            }
            .into(),
        );
    }
    match prune {
        Ok(o) if o.failed == 0 => None,
        Ok(o) => Some(
            ReplicationError::PruneIncomplete {
                failed: o.failed,
                total: o.pruned + o.stale_removed + o.failed,
            }
            .into(),
        ),
        Err(e) => Some(cr_list_error("pruning", e)),
    }
}
