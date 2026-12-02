//! The batch delete-Job leak backstop (mass-deletion protection, M5a), and
//! the paginated complete LISTs it depends on.

use std::collections::HashSet;

use k8s_openapi::api::batch::v1::Job;
use kube::api::{DeleteParams, ListParams};
use kube::{Api, ResourceExt};

use kopiur_api::snapshot::Snapshot;

use crate::consts::{
    MANAGED_BY_LABEL, MANAGED_BY_VALUE, OP_LABEL, OP_SNAPSHOT_DELETE_BATCH,
    SNAPSHOT_CLEANUP_FINALIZER,
};

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;

// --- Batch delete-Job leak backstop (mass-deletion protection, M5a) ---------
//
// The batch dispatcher reaps its own terminal Jobs (succeeded once every member
// drained, failed after a back-off), but batch Jobs carry NO
// `ttlSecondsAfterFinished` — so a controller crash mid-reap, or a Job whose
// members all drained without a subsequent reconcile of the reaping CR, can
// leak a terminal Job forever. This backstop reaps the truly-orphaned ones. It
// is NOT the accounting path: the dispatcher owns the `kopiur_snapshot_delete_batch_jobs`
// counter (single increment at its reap), so this pass increments nothing and
// only logs — double-counting a Job the dispatcher already counted would corrupt
// the outcome series.

/// Page size for the sweep's full `Snapshot` read.
const SWEEP_LIST_PAGE_SIZE: u32 = 500;

/// LIST every `Snapshot` in scope, following `continue` tokens to completion.
///
/// This was a single unbounded, unpaginated, cluster-wide LIST — a full-object
/// dump of every Snapshot CR in the cluster in one response, 60s after every
/// controller start. During #319's restart storms that was fifteen extra
/// full-fleet dumps a day, landing in the tail of the startup watch burst.
///
/// Paginated rather than merely `.limit()`ed, because **completeness is
/// load-bearing here**: [`finalizer_holding_snapshot_uids`] SPARES batch delete
/// Jobs, so a silently truncated read would look like "no Snapshot holds a
/// finalizer" and reap Jobs that are still needed. A partial page is an error
/// that aborts the pass, exactly like a failed list.
pub(super) async fn list_all_snapshots(api: &Api<Snapshot>) -> kube::Result<Vec<Snapshot>> {
    list_all(api).await
}

/// LIST every object of `K` in scope, following `continue` tokens to completion.
/// Completeness is load-bearing for every caller: a truncated read would make
/// the owners on the missing pages look absent.
pub(super) async fn list_all<K>(api: &Api<K>) -> kube::Result<Vec<K>>
where
    K: Clone + std::fmt::Debug + serde::de::DeserializeOwned,
{
    let mut all = Vec::new();
    let mut token: Option<String> = None;
    loop {
        let mut lp = ListParams::default().limit(SWEEP_LIST_PAGE_SIZE);
        if let Some(t) = &token {
            lp = lp.continue_token(t);
        }
        let page = api.list(&lp).await?;
        token = page.metadata.continue_.clone().filter(|t| !t.is_empty());
        all.extend(page.items);
        if token.is_none() {
            return Ok(all);
        }
    }
}

/// The UIDs of `Snapshot`s (from the sweep's OWN list) still holding the cleanup
/// finalizer — the "delete still pending" set that SPARES a batch Job. Because the
/// sweep LISTs Snapshots directly (a complete read, not the possibly-cold reflector
/// store the dispatcher guards), the set is always trustworthy here; a failed list
/// aborts the whole pass upstream, never reaping on an empty read.
pub fn finalizer_holding_snapshot_uids(snapshots: &[Snapshot]) -> HashSet<String> {
    snapshots
        .iter()
        .filter(|s| {
            s.finalizers()
                .iter()
                .any(|f| f == SNAPSHOT_CLEANUP_FINALIZER)
        })
        .filter_map(|s| s.uid())
        .collect()
}

/// Select the LEAKED terminal batch delete Jobs out of `jobs`: a Job is a
/// candidate only when ALL of these hold —
///
/// 1. labelled `managed-by=kopiur` AND the batch op (`op=snapshot-delete-batch`),
/// 2. TERMINAL ([`crate::snapshot::job_terminal_state`] `is_some`),
/// 3. older than `min_age_secs`, and
/// 4. NONE of its member UIDs ([`crate::snapshot::batch_job_members`]) still hold
///    the cleanup finalizer (`finalizer_holding`) — i.e. every member drained, so
///    the Job's work is fully consumed and it can only be a leak.
///
/// Guard 4 is the real protection: a still-held member means that member's delete
/// is pending (a succeeded Job not yet observed, or a failed Job about to re-fire),
/// so the sweep never races an in-flight retry. `now_unix` is the injected clock,
/// mirroring [`sweep_candidates`].
pub fn batch_job_sweep_candidates<'a>(
    jobs: &'a [Job],
    finalizer_holding: &HashSet<String>,
    min_age_secs: i64,
    now_unix: i64,
) -> Vec<&'a Job> {
    jobs.iter()
        .filter(|j| is_leaked_batch_job(j, finalizer_holding, min_age_secs, now_unix))
        .collect()
}

/// Whether ONE Job is a leaked terminal batch delete Job (see
/// [`batch_job_sweep_candidates`]). Early returns keep each guard readable.
fn is_leaked_batch_job(
    job: &Job,
    finalizer_holding: &HashSet<String>,
    min_age_secs: i64,
    now_unix: i64,
) -> bool {
    let labels = job.metadata.labels.as_ref();
    let has =
        |key: &str, val: &str| labels.is_some_and(|l| l.get(key).map(String::as_str) == Some(val));
    if !has(MANAGED_BY_LABEL, MANAGED_BY_VALUE) || !has(OP_LABEL, OP_SNAPSHOT_DELETE_BATCH) {
        return false;
    }
    // Only terminal Jobs leak; a live batch is the dispatcher's to poll.
    if crate::snapshot::job_terminal_state(job).is_none() {
        return false;
    }
    let members = crate::snapshot::batch_job_members(job);
    // A member still holding the finalizer means its delete is still pending —
    // never reap the Job out from under an in-flight (or retrying) member.
    if members.iter().any(|u| finalizer_holding.contains(u)) {
        return false;
    }
    let age_secs = job
        .metadata
        .creation_timestamp
        .as_ref()
        .map(|t| now_unix - t.0.as_second())
        // No creationTimestamp (only hand-built test objects) → treat as new.
        .unwrap_or(0);
    age_secs >= min_age_secs
}

/// Delete the leaked terminal batch delete Jobs (background propagation, so their
/// pods go too), tolerating a 404. Per-item failures warn and skip; NO metric —
/// the dispatcher is the accounting path (module doc).
pub(super) async fn delete_batch_job_victims(client: &kube::Client, victims: Vec<&Job>) -> usize {
    let mut deleted = 0;
    for job in victims {
        let ns = job.namespace().unwrap_or_default();
        let name = job.name_any();
        let api: Api<Job> = Api::namespaced(client.clone(), &ns);
        match api.delete(&name, &DeleteParams::background()).await {
            Ok(_) => {
                deleted += 1;
                tracing::info!(job = %name, namespace = %ns,
                    "deleted leftover finished batch delete Job");
            }
            Err(kube::Error::Api(ae)) if ae.code == 404 => {}
            Err(e) => {
                tracing::warn!(job = %name, namespace = %ns, error = %e,
                    "could not delete leftover batch delete Job (skipped)");
            }
        }
    }
    deleted
}
