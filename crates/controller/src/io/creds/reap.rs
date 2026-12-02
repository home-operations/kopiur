//! Best-effort reaping of projected credential copies: one index, the
//! trailing-copy shrink, and the whole-projection reap.

use super::*;

use kube::ResourceExt;

/// Outcome of one best-effort reap of a projected copy (see [`reap_projected_copy`]).
pub(super) enum ReapSignal {
    /// Deleted (or vanished/changed concurrently — treated as done).
    Deleted,
    /// No Secret of that name exists.
    Absent,
    /// Exists but is not ours to delete (no marker / different owner).
    Kept,
    /// The API call failed. Distinct from [`Self::Kept`]: nothing is owed on a copy
    /// that was never ours, but a copy we could not *reach* may still be there, and a
    /// caller that treats the two alike would record the reap as settled and never
    /// look again.
    Errored,
    /// The operator lacks the `secrets` delete verb (HTTP 403) — the chart's
    /// projection grant predates the sweep. Stop trying; never fail the run.
    Forbidden,
}

/// Delete of ONE stable projected copy, fail-closed: only a marker-labeled
/// Secret controller-owned by `owner_uid` is deleted, via the sweep's shared
/// precondition-pinned delete kernel (a concurrent re-apply bumps the RV and
/// the delete 409s — the copy is spared and re-evaluated next run).
/// 404/409/403 never propagate as errors.
///
/// The pre-check is a METADATA-ONLY GET (#382 M2b): the reapability decision
/// reads labels + ownerRefs, and the precondition pin reads uid +
/// resourceVersion — all metadata — so the Secret payload never crosses the
/// wire on this (per-run, often multi-index) path.
pub(super) async fn reap_projected_copy(
    dst: &Api<Secret>,
    name: &str,
    owner_uid: &str,
) -> Result<ReapSignal> {
    let Some(existing) = dst.get_metadata_opt(name).await? else {
        return Ok(ReapSignal::Absent);
    };
    if !is_reapable_projected_copy(&existing.metadata, owner_uid) {
        return Ok(ReapSignal::Kept);
    }
    use crate::sweep::DeleteOutcome;
    match crate::sweep::delete_with_preconditions(
        dst,
        name,
        existing.uid(),
        existing.resource_version(),
    )
    .await?
    {
        DeleteOutcome::Deleted => Ok(ReapSignal::Deleted),
        // Gone or changed since our GET: spared, re-evaluated next run.
        DeleteOutcome::Spared => Ok(ReapSignal::Kept),
        DeleteOutcome::Forbidden => Ok(ReapSignal::Forbidden),
    }
}

/// [`reap_projected_copy`] made **infallible** for the cleanup paths: shared
/// Deleted/Forbidden logging (the actionable 403 remediation text lives in
/// exactly one place), and any other error is warned and swallowed — cleanup
/// must never fail a run whose credentials already resolved. `what` names the
/// copy's state for the log line (e.g. "stale", "leftover").
pub(super) async fn reap_quietly(
    dst: &Api<Secret>,
    name: &str,
    owner_uid: &str,
    job_ns: &str,
    what: &str,
) -> ReapSignal {
    let signal = match reap_projected_copy(dst, name, owner_uid).await {
        Ok(signal) => signal,
        Err(e) => {
            tracing::warn!(secret = %name, namespace = %job_ns, what, error = %e,
                "could not delete projected credentials copy; retrying next run");
            return ReapSignal::Errored;
        }
    };
    match signal {
        ReapSignal::Deleted => {
            tracing::info!(secret = %name, namespace = %job_ns, what,
                "deleted projected credentials copy");
        }
        ReapSignal::Forbidden => {
            tracing::warn!(secret = %name, namespace = %job_ns, what,
                flag = crate::consts::CREDENTIAL_PROJECTION_FLAG,
                "cannot delete projected credentials copy: the operator lacks `secrets` \
                 delete. Upgrade the Helm release, or delete the Secret by hand");
        }
        ReapSignal::Absent | ReapSignal::Kept | ReapSignal::Errored => {}
    }
    signal
}

/// Reap stale trailing projected copies after the source-Secret set shrank
/// (e.g. a backend re-config folded the auth keys into the password Secret:
/// 2 refs -> 1 leaves `{prefix}-creds-1` behind). Walks indices upward from
/// `start_idx` until a name is absent, foreign, forbidden, or errored.
/// Infallible by design — a failure here must never fail the run.
pub(super) async fn shrink_trailing_copies(
    dst: &Api<Secret>,
    prefix: &CredsPrefix,
    start_idx: usize,
    owner_uid: &str,
    job_ns: &str,
) {
    // When the live source set already covers every index the projector can
    // ever write, no trailing copy can exist — skip the walk entirely instead
    // of paying a guaranteed-Absent probe GET per run (#382 M2b).
    if shrink_walk_is_vacuous(start_idx) {
        return;
    }
    for idx in start_idx.. {
        let name = prefix.secret_name(idx);
        match reap_quietly(dst, &name, owner_uid, job_ns, "stale (source set shrank)").await {
            ReapSignal::Deleted => {}
            ReapSignal::Absent | ReapSignal::Kept | ReapSignal::Errored | ReapSignal::Forbidden => {
                break;
            }
        }
    }
}

/// The most projected copies one consumer can ever have — see
/// [`kopiur_api::creds::MAX_CREDS_IDX`] (the bound lives next to
/// [`mover_creds_secret_refs`](crate::io::mover_creds_secret_refs), whose output it
/// describes).
pub(super) const MAX_CREDS_IDX: usize = kopiur_api::creds::MAX_CREDS_IDX;

/// **Pure.** Whether the trailing-copy shrink walk starting at `start_idx`
/// (= the live source-ref count) cannot possibly find anything: the projector
/// never writes an index above [`MAX_CREDS_IDX`], so a walk starting past it
/// would only ever probe names that cannot exist ([`shrink_trailing_copies`]).
pub(super) fn shrink_walk_is_vacuous(start_idx: usize) -> bool {
    start_idx > MAX_CREDS_IDX
}

/// Reap EVERY projected copy of `prefix` — the whole-projection reap a consumer runs
/// once its mover Job can no longer read them.
///
/// Returns whether the reap is **settled**: nothing of ours is left, so the caller may
/// durably record it and stop looking. `false` means a copy we could not remove may
/// still be out there (a 403, or an API error), so the caller must not stamp it done.
/// Infallible either way — cleanup must never fail a run that already succeeded.
///
/// Unlike [`shrink_trailing_copies`], which walks *past* the live set, this visits
/// every index unconditionally rather than stopping at the first gap. `-creds-0` being
/// absent says nothing about `-creds-1`: an earlier reap could have been interrupted
/// between them, and stopping early would strand a live credential copy in a way that
/// looks exactly like a clean reap.
pub(crate) async fn reap_projection(
    dst: &Api<Secret>,
    prefix: &CredsPrefix,
    owner_uid: &str,
    job_ns: &str,
    what: &str,
) -> ReapOutcome {
    let mut out = ReapOutcome {
        deleted: 0,
        settled: true,
    };
    for idx in 0..=MAX_CREDS_IDX {
        match reap_quietly(dst, &prefix.secret_name(idx), owner_uid, job_ns, what).await {
            ReapSignal::Deleted => out.deleted += 1,
            // Never ours to begin with: nothing owed on this index.
            ReapSignal::Absent | ReapSignal::Kept => {}
            // A copy may survive that we did not remove. Don't let the caller stamp
            // the reap as done — the 403 is actionable (the log names the Helm flag),
            // and the periodic sweep is the backstop for the transient case.
            ReapSignal::Forbidden | ReapSignal::Errored => out.settled = false,
        }
    }
    out
}

/// What one whole-projection reap did (see [`reap_projection`]).
pub(crate) struct ReapOutcome {
    /// Copies actually deleted by this call.
    pub deleted: usize,
    /// Nothing of ours is left: the caller may durably record the reap and stop
    /// looking. `false` ⇒ a copy we could not remove may still exist.
    pub settled: bool,
}
