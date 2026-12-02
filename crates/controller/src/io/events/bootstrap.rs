//! Classifying a repository bootstrap Job: its terminal state, its
//! `(result, job state)` outcome, and the result-less failure messages.

use super::*;

use k8s_openapi::api::batch::v1::Job;

use kopiur_kopia::KopiaErrorClass;

/// Terminal state of a mover Job, including WHY it failed (issue #414).
///
/// The one-bit `job_terminal_state` collapse threw the Job `Failed` condition's
/// `reason` away, which made a deadline-killed bootstrap ("connect slower than
/// `activeDeadlineSeconds`") indistinguishable from a crashed or never-scheduled
/// mover ("backend/environment broken") — two failures with opposite
/// remediations. This enum keeps the distinction typed end-to-end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoverJobTerminal {
    /// The Job's `Complete` condition is `True` (or `status.succeeded >= 1`).
    Complete,
    /// The Job's `Failed` condition is `True`. `deadline_exceeded` is whether
    /// that condition's `reason` is the upstream `DeadlineExceeded`
    /// (`batchv1.JobReasonDeadlineExceeded`) — the Job was killed by its
    /// `activeDeadlineSeconds`, not by its pods' own exits.
    Failed {
        /// `reason == "DeadlineExceeded"` on the `Failed` condition.
        deadline_exceeded: bool,
    },
}

/// Classify a mover Job's terminal state: `None` = still running. The typed
/// sibling of `snapshot::job_terminal_state` (which now wraps this so the two
/// can never diverge). Reads the `Failed` condition — not the newer
/// `FailureTarget` — so classification lands exactly when the Job goes
/// terminal; keeps the succeeded-count fallback for conditions not yet
/// populated.
pub fn mover_job_terminal(job: &Job) -> Option<MoverJobTerminal> {
    let status = job.status.as_ref()?;
    if let Some(conds) = status.conditions.as_ref() {
        for c in conds {
            if c.status == "True" {
                match c.type_.as_str() {
                    "Complete" => return Some(MoverJobTerminal::Complete),
                    "Failed" => {
                        return Some(MoverJobTerminal::Failed {
                            deadline_exceeded: c.reason.as_deref() == Some("DeadlineExceeded"),
                        });
                    }
                    _ => {}
                }
            }
        }
    }
    // Fall back to counts when conditions aren't populated yet.
    if status.succeeded.unwrap_or(0) >= 1 {
        return Some(MoverJobTerminal::Complete);
    }
    None
}

/// The terminal outcome of a repository bootstrap Job, derived purely from the
/// `(result, job state)` pair. Exhaustive (ADR §5.5): the success arm **owns**
/// the [`BootstrapResult`], so the reconciler binds it by `match` instead of
/// asserting an invariant with `.expect()` — an unreadable-success state is
/// unrepresentable. Shared by the `Repository` and `ClusterRepository`
/// finalizers.
pub enum BootstrapOutcome {
    /// The Job completed but the result ConfigMap is not readable yet (a
    /// write/propagation race) — requeue briefly rather than guessing. A truly
    /// result-less Job stays terminal-`Failed` on the next pass.
    ResultPending,
    /// A terminal, typed failure (kopia rejection or a result-less failed Job).
    Failed(BootstrapFailure),
    /// The bootstrap succeeded; carries the mover's result.
    Succeeded(Box<kopiur_mover::bootstrap::BootstrapResult>),
}

/// Classify a bootstrap Job's `(result, job terminal state)` into a
/// [`BootstrapOutcome`]. Pure, so the mapping is unit-tested.
///
/// `seed_armed` is whether THIS launch carried a `spec.seed` payload (issue
/// #380). It is what makes the mover-skew guard possible: `BootstrapResult.seed`
/// is mover-authored and every seed-armed success emits one, so a seed-armed
/// success WITHOUT one is proof the running image is too old to have understood
/// the request — and it is refused here, before any caller can read `Ready` out
/// of it. Passing `false` (a bootstrap that armed nothing) keeps the pre-#380
/// mapping byte-for-byte.
///
/// `deadline_secs` is the `activeDeadlineSeconds` the Job actually ran with
/// (read off its spec), carried into [`BootstrapFailure::JobDeadlineExceeded`]
/// so the condition message names the real limit (issue #414). A mover-written
/// result always outranks the Job's infrastructure verdict: the deadline arm is
/// reachable only when the Job died result-less.
pub fn bootstrap_outcome(
    result: Option<kopiur_mover::bootstrap::BootstrapResult>,
    job: MoverJobTerminal,
    job_name: &str,
    seed_armed: bool,
    deadline_secs: i64,
) -> BootstrapOutcome {
    match result {
        None => match job {
            MoverJobTerminal::Complete => BootstrapOutcome::ResultPending,
            MoverJobTerminal::Failed {
                deadline_exceeded: true,
            } => BootstrapOutcome::Failed(BootstrapFailure::JobDeadlineExceeded {
                job_name: job_name.to_string(),
                deadline_secs,
            }),
            MoverJobTerminal::Failed {
                deadline_exceeded: false,
            } => BootstrapOutcome::Failed(BootstrapFailure::JobFailedWithoutResult {
                job_name: job_name.to_string(),
            }),
        },
        // The mover declined to create an absent repo because `create.enabled` is
        // off: a kopiur policy outcome, not a kopia class. Keyed on the shared
        // sentinel label (checked before the generic Backend mapping) so it surfaces
        // an actionable "enable create" reason, not a bare `NotFound`.
        Some(r)
            if !r.success
                && r.failure.as_ref().map(|f| f.kopia_error_class.as_str())
                    == Some(kopiur_mover::bootstrap::REPOSITORY_NOT_INITIALIZED_CLASS) =>
        {
            BootstrapOutcome::Failed(BootstrapFailure::RepositoryNotInitialized)
        }
        // #435's sibling sentinel: the backend is empty but this repository was
        // once `Ready`, so the decline needs the re-initialize hint, not "enable
        // create". Checked before the generic `Backend` mapping for the same
        // reason as the arm above — `from_label` would flatten it to `Unknown`.
        // Binding `f` in the guard (rather than re-reaching for `r.failure` in the
        // body) keeps `reinitialize_blocked_message` the SINGLE producer of this
        // text: an `unwrap_or_else` fallback here would be a second, unreachable
        // copy of copy the whole change goes out of its way to single-source.
        Some(r)
            if !r.success
                && r.failure.as_ref().is_some_and(|f| {
                    f.kopia_error_class
                        == kopiur_mover::bootstrap::REPOSITORY_REINITIALIZE_BLOCKED_CLASS
                }) =>
        {
            let message = r
                .failure
                .map(|f| f.message)
                .expect("the guard proved `failure` is present");
            BootstrapOutcome::Failed(BootstrapFailure::RepositoryReinitializeBlocked { message })
        }
        // The seed sentinels + the mover's internal-inconsistency class (#380),
        // checked before the generic Backend mapping for the same reason: they
        // are kopiur outcomes, not kopia stderr, and `from_label` would flatten
        // every one of them to `Unknown`.
        Some(r)
            if !r.success
                && r.failure
                    .as_ref()
                    .and_then(|f| SeedFailure::from_class(&f.kopia_error_class))
                    .is_some() =>
        {
            let failure = r
                .failure
                .as_ref()
                .and_then(|f| SeedFailure::from_class(&f.kopia_error_class))
                .unwrap_or(SeedFailure::SourceNotFound);
            BootstrapOutcome::Failed(BootstrapFailure::Seed {
                failure,
                message: r
                    .failure
                    .as_ref()
                    .map(|f| f.message.clone())
                    .unwrap_or_else(|| failure.reason().to_string()),
            })
        }
        Some(r)
            if !r.success
                && r.failure.as_ref().map(|f| f.kopia_error_class.as_str())
                    == Some(kopiur_mover::bootstrap::BOOTSTRAP_INTERNAL_INCONSISTENCY_CLASS) =>
        {
            BootstrapOutcome::Failed(BootstrapFailure::InternalInconsistency {
                message: r
                    .failure
                    .as_ref()
                    .map(|f| f.message.clone())
                    .unwrap_or_else(|| "the bootstrap mover reported a broken invariant".into()),
            })
        }
        Some(r) if !r.success => BootstrapOutcome::Failed(BootstrapFailure::Backend {
            class: r
                .failure
                .as_ref()
                .map(|f| KopiaErrorClass::from_label(&f.kopia_error_class))
                .unwrap_or(KopiaErrorClass::Unknown),
            message: r
                .failure
                .as_ref()
                .map(|f| f.message.clone())
                .unwrap_or_else(|| "repository bootstrap failed".to_string()),
        }),
        // The mover-skew guard (#380). A seed-armed SUCCESS must acknowledge the
        // seed; one that does not was produced by an image that never saw the
        // field, so it Ready-ed an empty repository.
        Some(r) if seed_armed && r.seed.is_none() => {
            BootstrapOutcome::Failed(BootstrapFailure::SeedMoverTooOld)
        }
        Some(r) => BootstrapOutcome::Succeeded(Box::new(r)),
    }
}

/// The actionable message for a bootstrap Job that failed without writing a
/// result. Pure so the exact text is unit-asserted. Names the Job, explains the
/// likely causes, and gives the concrete commands to find the real error.
pub fn bootstrap_job_failed_message(job_name: &str) -> String {
    format!(
        "bootstrap Job `{job_name}` failed without a result (the mover pod crashed, was evicted, \
         or never scheduled, e.g. a missing mover ServiceAccount). Check `kubectl describe job/{job_name}` and \
         `kubectl logs job/{job_name}`."
    )
}

/// The actionable message for a bootstrap Job killed by its
/// `activeDeadlineSeconds` (issue #414). Pure so the exact text is
/// unit-asserted; volatile-free per state — `deadline_secs` is the limit the
/// killed Job ran with, which only changes when the spec (or the deadline
/// escalation streak) actually changes, so the guarded status write stays a
/// no-op across repeated identical kills.
pub fn bootstrap_deadline_exceeded_message(job_name: &str, deadline_secs: i64) -> String {
    format!(
        "bootstrap Job `{job_name}` hit its activeDeadlineSeconds ({deadline_secs}s) before kopia \
         connected; the backend may just be slow. kopiur retries with a progressively longer \
         deadline. Fix: raise `spec.bootstrap.failurePolicy.activeDeadlineSeconds`, or run \
         maintenance to compact indexes."
    )
}
