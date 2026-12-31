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
    if selected.is_empty() {
        let stats = SnapshotReplicationRunStats {
            incomplete_skipped: incomplete_skipped.len(),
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
        return Ok(None);
    }
    let dest_before = match dest_client.snapshot_list_all().await {
        Ok(l) => l,
        Err(e) => {
            srepl_terminal_kopia(&spec.target_ref, Op::DestSnapshotList, e).await?;
            unreachable!("srepl_terminal_kopia always errors");
        }
    };
    let dest_before_keys = srepl::dest_keys(&dest_before, &selected);

    let sources = if op.include.is_empty() && op.exclude.is_empty() {
        MigrateSources::All
    } else {
        MigrateSources::List(selected.iter().map(srepl::triple_spec).collect())
    };
    if let Err(e) = dest_client
        .snapshot_migrate(&SnapshotMigrateOptions {
            source_config_path: paths.source_config.clone(),
            sources,
            latest_only: op.latest_only,
            parallel: op.parallel,
            policies: op.policies.to_kopia(),
        })
        .await
    {
        srepl_terminal_kopia(&spec.target_ref, Op::SnapshotMigrate, e).await?;
        unreachable!("srepl_terminal_kopia always errors");
    }

    let dest_after = match dest_client.snapshot_list_all().await {
        Ok(l) => l,
        Err(e) => {
            srepl_terminal_kopia(&spec.target_ref, Op::DestSnapshotList, e).await?;
            unreachable!("srepl_terminal_kopia always errors");
        }
    };
    let missing =
        srepl::missing_after_migrate(&source_list, &selected, &dest_after, op.latest_only);
    let expected = srepl::expected_keys(&source_list, &selected, op.latest_only);
    let dest_after_keys = srepl::dest_keys(&dest_after, &selected);
    let stats = SnapshotReplicationRunStats {
        identities_selected: selected.len(),
        snapshots_copied: dest_after_keys.difference(&dest_before_keys).count(),
        already_present: expected.intersection(&dest_before_keys).count(),
        failed: missing.len(),
        pruned: 0,
        incomplete_skipped: incomplete_skipped.len(),
    };
    let expected_len = expected.len();
    Ok(Some(SreplRunData {
        source_list,
        selected,
        dest_after,
        missing,
        expected_len,
        stats,
    }))
}

/// Steps 8–9 of the replicate flow: copy-CR reconciliation over the FULL
/// correspondence set (runs even when the migrate partially failed — a mover
/// that died between migrate and CR creation heals here on the next run, and
/// a partial run's arrived copies get their CRs immediately), the post-verify
/// and copy-CR failure terminals, then pruning per the carried mode over the
/// three-label candidate set (mirror-source correlates against the source's
/// FULL key set so narrowing the selection never deletes copies whose
/// snapshots still exist). Every failure PATCHes the terminal failed body with
/// the stats gathered so far; callers just `?`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn srepl_sync_and_prune(
    spec: &MoverWorkSpec,
    op: &SnapshotReplicateOp,
    source_list: &[kopiur_kopia::SnapshotListEntry],
    selected: &std::collections::BTreeSet<srepl::IdentityTriple>,
    dest_after: &[kopiur_kopia::SnapshotListEntry],
    missing: &[srepl::SnapKey],
    expected_len: usize,
    stats: &mut SnapshotReplicationRunStats,
) -> Result<()> {
    let kube_client = match kube_client().await {
        Ok(c) => c,
        Err(err) => {
            srepl_terminal(&spec.target_ref, err, Some(stats)).await?;
            unreachable!("srepl_terminal always errors");
        }
    };
    let api: kube::Api<kopiur_api::snapshot::Snapshot> =
        kube::Api::namespaced(kube_client, &spec.target_ref.namespace);
    let correspondence = srepl::correspondence_set(source_list, selected, dest_after);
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
            let err = MoverError::from(ReplicationError::ReplicationCrList {
                context: "copy-CR reconciliation",
                source: Box::new(e),
            });
            srepl_terminal(&spec.target_ref, err, Some(stats)).await?;
            unreachable!("srepl_terminal always errors");
        }
    };
    info!(
        ensured = sync.ensured,
        failed = sync.failed,
        total = sync.total,
        "reconciled replicated copy Snapshot CRs"
    );

    // Post-verify misses are the more fundamental failure; copy-CR failures
    // surface only when the data itself all arrived.
    if !missing.is_empty() {
        let err = MoverError::from(ReplicationError::MigrateIncomplete {
            missing: missing.len(),
            expected: expected_len,
            sample: srepl::missing_sample(missing, kopiur_mover::error::MISSING_SAMPLE_CAP),
        });
        srepl_terminal(&spec.target_ref, err, Some(stats)).await?;
        unreachable!("srepl_terminal always errors");
    }
    if sync.failed > 0 {
        let err = MoverError::from(ReplicationError::CopyCrSyncIncomplete {
            failed: sync.failed,
            total: sync.total,
        });
        srepl_terminal(&spec.target_ref, err, Some(stats)).await?;
        unreachable!("srepl_terminal always errors");
    }

    let source_keys = srepl::all_keys(source_list);
    match srepl::prune_copy_crs(
        &api,
        &spec.target_ref.name,
        &op.destination_repository.uid,
        &op.pruning,
        &source_keys,
    )
    .await
    {
        Ok((pruned, 0)) => {
            stats.pruned = pruned;
            Ok(())
        }
        Ok((pruned, failed)) => {
            stats.pruned = pruned;
            let err = MoverError::from(ReplicationError::PruneIncomplete {
                failed,
                total: pruned + failed,
            });
            srepl_terminal(&spec.target_ref, err, Some(stats)).await
        }
        Err(e) => {
            let err = MoverError::from(ReplicationError::ReplicationCrList {
                context: "pruning",
                source: Box::new(e),
            });
            srepl_terminal(&spec.target_ref, err, Some(stats)).await
        }
    }
}
