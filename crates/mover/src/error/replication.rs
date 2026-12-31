//! Snapshot/repository replication failures raised by the mover itself: a
//! missing destination password, an incomplete migrate post-verify, and the
//! dest-side copy-CR reconciliation/pruning waves.

/// How many missing `(identity, startTime)` pairs a [`ReplicationError::MigrateIncomplete`] message
/// lists before truncating — the status message must stay readable (and under the apiserver's
/// limits) even when a whole first-full-history run failed.
pub const MISSING_SAMPLE_CAP: usize = 10;

/// Longest kopia line [`migrate_problems`] quotes.
const PROBLEM_QUOTE_BYTES: usize = 300;

/// One sentence on what a migrate that left snapshots missing reported, without
/// its final period. It quotes one problem, so `kubectl describe` already says
/// why, and prefers the line about a source that was given up on over one about
/// a single file (#934). It also says when kopia reported nothing, so nobody
/// searches the log for an error that is not there. The same problems always
/// give the same text.
pub fn migrate_problems(report: &kopiur_kopia::MigrateReport) -> String {
    let given_up = |p: &&String| p.starts_with("unable to migrate");
    let Some(quote) = report
        .problems
        .iter()
        .find(given_up)
        .or_else(|| report.problems.first())
    else {
        return "kopia reported no error, so they were probably deleted from one of the \
                repositories during the run"
            .to_string();
    };
    let cut = kopiur_api::recorded::truncate_utf8(quote, PROBLEM_QUOTE_BYTES);
    let dots = if cut.len() < quote.len() { "…" } else { "" };
    let count = report.problems.len();
    format!("kopia reported {count} problem(s), see the pod logs. One of them: {cut}{dots}")
}

/// A replication run the mover failed outside a kopia invocation. Wrapped
/// transparently by [`MoverError::Replication`](super::MoverError::Replication),
/// so the message is exactly the variant's own.
#[derive(Debug, thiserror::Error)]
pub enum ReplicationError {
    /// The replication destination's kopia password env var is unset. The
    /// controller injects it via a `secretKeyRef` under the dedicated name so
    /// it can never collide with the source's `KOPIA_PASSWORD`.
    #[error(
        "the replication destination's kopia password is missing (${env_key} is unset). Fix: \
         check that the destination repository's encryption Secret (or its projected copy) \
         exists"
    )]
    DestPasswordMissing {
        /// The env var that should carry the destination password
        /// ([`crate::env::DEST_KOPIA_PASSWORD`]).
        env_key: &'static str,
    },

    /// kopia's own retention is still in effect for some identities after the pin
    /// was written, so a migrate could delete copies while it runs (#935).
    #[error(
        "nothing was copied, because kopia's own retention could not be turned off for {count} \
         identit(ies) in the destination and could delete copies: {sample}. Fix: turn it off in \
         the destination's global policy with `kopia policy set --global \
         --keep-latest={max} --keep-hourly={max} --keep-daily={max} --keep-weekly={max} \
         --keep-monthly={max} --keep-annual={max}`, and remove `keep-*` values from more specific \
         policies of these identities",
        max = crate::workspec::KOPIA_KEEP_MAX
    )]
    RetentionNotPinned {
        /// How many identities are still exposed.
        count: usize,
        /// Up to [`MISSING_SAMPLE_CAP`] of them.
        sample: String,
    },

    /// `kopia snapshot migrate` exited 0 but the post-verify listing found
    /// expected `(identity, startTime)` pairs missing on the destination.
    /// kopia's per-source migration goroutines only LOG their errors, so exit
    /// code 0 does not mean every selected snapshot arrived — the post-verify
    /// is the real success gate.
    #[error(
        "snapshot replication is incomplete: {missing} of {expected} snapshot(s) did not \
         arrive on the destination. {reported}. \
         Missing (up to {sample_cap} shown): {sample}. Retried automatically; only missing \
         snapshots are copied",
        sample_cap = MISSING_SAMPLE_CAP
    )]
    MigrateIncomplete {
        /// How many expected snapshots are missing on the destination.
        missing: usize,
        /// How many snapshots were expected in total.
        expected: usize,
        /// A capped, human-readable `identity@startTime` sample list.
        sample: String,
        /// What kopia said about it ([`migrate_problems`]).
        reported: String,
    },

    /// Some dest-side copy `Snapshot` CRs could not be created/stamped/deduped
    /// this run. The reconciliation is SSA-idempotent and re-runs over the full
    /// correspondence set every run, so a retry converges.
    #[error(
        "snapshot replication copied data but {failed} of {total} destination Snapshot CR(s) \
         could not be created or updated (errors are in the mover pod logs). The next run \
         retries them"
    )]
    CopyCrSyncIncomplete {
        /// How many copy-CR reconciliations failed.
        failed: usize,
        /// The correspondence set's size.
        total: usize,
    },

    /// A copy-CR LIST (the reconciliation's or pruning's candidate read)
    /// failed, so the whole wave could not even start.
    #[error(
        "snapshot replication could not list Snapshot CRs for {context}: {source}. Fix: check \
         the snapshot-replication mover Role grants get/list/create/patch/delete on snapshots \
         and patch on snapshots/status. The run will be retried"
    )]
    ReplicationCrList {
        /// Which wave needed the LIST ("copy-CR reconciliation" / "pruning").
        context: &'static str,
        /// The underlying kube error (boxed, see [`MoverError::KubeClient`](super::MoverError::KubeClient)).
        #[source]
        source: Box<kube::Error>,
    },

    /// Some prune deletes (retention/mirrorSource) failed this run. Pruning
    /// re-selects from live state every run, so a retry converges.
    #[error(
        "snapshot replication pruning: {failed} of {total} Snapshot CR delete(s) failed \
         (errors are in the mover pod logs). The next run retries them"
    )]
    PruneIncomplete {
        /// How many prune deletes failed.
        failed: usize,
        /// How many prune deletes were attempted.
        total: usize,
    },
}
