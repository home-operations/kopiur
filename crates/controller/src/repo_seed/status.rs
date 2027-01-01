//! Folding seed outcomes into `status.seed` and the `Seeded` condition.

use kopiur_api::seed::{SeedMode, SeedSpec, SeedStatus};
use kopiur_mover::bootstrap::SeedOutcome;

/// How a successful seed folds into the repository's status (issue #380).
pub(crate) struct SeedSuccess {
    /// The `status.seed` merge patch.
    pub status: serde_json::Value,
    /// `reason` for the `Seeded=True` condition: `Seeded` when data was copied,
    /// `AlreadyInitialized` for the standing no-op.
    pub reason: &'static str,
    /// The condition message.
    pub message: String,
    /// The metric `outcome` label.
    pub outcome: crate::metrics::SeedOutcomeLabel,
    /// The `RepositorySeeded` Event note, or `None` for the no-op (nothing
    /// happened, so nothing to announce).
    pub event: Option<String>,
}

/// **Pure.** Map the mover's [`SeedOutcome`] onto status, condition, metric and
/// Event.
///
/// `snapshotCount`/`snapshotsCopied` are mirrored verbatim rather than
/// recomputed: the outcome's counts are what the seed actually observed, and
/// `snapshotsCopied` is migrate-only by construction (a blob copy moves
/// storage, not manifests, so there is no per-snapshot copy count; its
/// `snapshotCount` is the SOURCE listing the mover took before the copy, which
/// for a byte-for-byte mirror is also what this repository ends up holding).
///
/// # Why `existing` — the fold must be BYTE-STABLE across re-folds
///
/// `finalize_bootstrap` re-enters on EVERY reconcile for as long as the
/// finished bootstrap Job lingers (it is deleted only on the probe arm), and it
/// re-reads the same result ConfigMap each time — so a seeding Job's outcome is
/// re-folded, unchanged, hundreds of times. Two properties make that pass a
/// no-op under [`crate::io::status_patch_is_noop`], and both need `existing`:
///
/// * `seededAt` is stamped ONCE, at the first fold, and reused verbatim
///   afterwards. Re-stamping `now` made every pass a fresh status write, which
///   bumped `resourceVersion`, re-triggered this reconciler through its own
///   primary watch and spun the repository at ~4 reconciles/second until the
///   Job's TTL. (A seed happens exactly once, so "when it completed" is a fact,
///   not a heartbeat — the same rule `seed_marker_patch` already applies to
///   `startedAt`.)
/// * the seed-attempt marker (`startedAt`) is carried FORWARD into the patch.
///   A merge patch would preserve it either way, but the no-op guard compares
///   the whole `seed` value: a partial sub-object can never equal the stored
///   one, so omitting the marker re-writes forever on its own.
pub(crate) fn seed_success_fold(
    outcome: &SeedOutcome,
    existing: Option<&SeedStatus>,
    now: &str,
) -> SeedSuccess {
    let mode = seed_mode_of(outcome);
    let mut status = serde_json::json!({
        "mode": mode,
        "source": outcome.source,
    });
    if let Some(started_at) = existing.and_then(|s| s.started_at.as_deref()) {
        status["startedAt"] = serde_json::Value::String(started_at.to_string());
    }
    if outcome.performed {
        // Set once; every later re-fold of the same lingering result reuses it.
        let seeded_at = existing.and_then(|s| s.seeded_at.as_deref()).unwrap_or(now);
        status["seededAt"] = serde_json::Value::String(seeded_at.to_string());
        if let Some(n) = outcome.snapshot_count {
            status["snapshotCount"] = serde_json::json!(n);
        }
        if let Some(n) = outcome.snapshots_copied {
            status["snapshotsCopied"] = serde_json::json!(n);
        }
        let damaged = match outcome.damaged_copies {
            None => String::new(),
            Some(n) => {
                status["damagedCopies"] = serde_json::json!(n);
                format!("; {n} of them lack files that kopia could not read from the source")
            }
        };
        let copied = outcome
            .snapshots_copied
            .or(outcome.snapshot_count)
            .unwrap_or(0);
        let message = format!(
            "seeded this repository from {} ({} mode); {copied} snapshot(s) present{damaged}",
            outcome.source,
            mode.as_str()
        );
        SeedSuccess {
            status: serde_json::json!({ "seed": status }),
            reason: kopiur_api::consts::SEEDED_REASON,
            message: message.clone(),
            outcome: crate::metrics::SeedOutcomeLabel::Seeded,
            event: Some(format!(
                "{message}. Re-apply your SnapshotPolicies to adopt this history, but check \
                 their retention and defaultDeletionPolicy first: adopted snapshots are \
                 pruned by retention right away."
            )),
        }
    } else {
        SeedSuccess {
            status: serde_json::json!({ "seed": status }),
            reason: kopiur_api::consts::ALREADY_INITIALIZED_REASON,
            message: format!(
                "spec.seed skipped: this repository already existed, so nothing was copied \
                 from {}",
                outcome.source
            ),
            outcome: crate::metrics::SeedOutcomeLabel::AlreadyInitialized,
            event: None,
        }
    }
}

/// **Pure.** Drop any `Seeded` condition from `conditions`.
///
/// Conditions are upsert-only everywhere else in this codebase, which is right
/// for a condition that always has a current answer — but `Seeded` does not:
/// once `spec.seed` is gone (or the bootstrap failed for a reason that says
/// nothing about the seed), there IS no true `Seeded` value, and leaving the
/// last one standing states something false. Three ways that bites, all of them
/// user-visible and none self-healing:
///
/// * a repository parked on `WaitingForSeedSource`, whose owner gives up,
///   removes `spec.seed` and enables `create` — it goes `Ready` carrying a
///   permanent phantom "blocked on Seeded=False";
/// * `spec.seed` removed while a seeding Job is in flight — the repository goes
///   `Ready` still claiming a copy is in progress;
/// * a seed-armed bootstrap that dies on a NON-seed failure (an `AuthFailure`
///   against this repository's own backend, say) — `Seeded=False/Seeding`
///   stands beside terminal `Failed`, telling the operator a copy is running
///   when nothing is.
///
/// A dropped condition is the honest answer in all three: `Bootstrapped` and
/// `Ready` already carry the real story.
pub(crate) fn drop_seed_condition(
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
    conditions
        .iter()
        .filter(|c| c.type_ != kopiur_api::consts::SEEDED_CONDITION)
        .cloned()
        .collect()
}

/// #380: fold a bootstrap FAILURE's seed story into the conditions array (which
/// a status patch replaces wholesale). A seed failure gets a `Seeded=False`
/// condition beside `Bootstrapped=False`; a failure with NOTHING to do with the
/// seed (an `AuthFailure` against this repository's own backend, a result-less
/// Job) drops any standing `Seeded` condition instead — see
/// [`drop_seed_condition`] for why a stale one lies. Shared by the
/// `Repository`/`ClusterRepository` failure finalizers.
pub(crate) fn seed_condition_fold(
    generation: Option<i64>,
    failure: &crate::io::BootstrapFailure,
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
    match failure.seed_reason() {
        Some(seed_reason) => crate::io::upsert_condition(
            conditions,
            kopiur_api::consts::SEEDED_CONDITION,
            false,
            seed_reason,
            &failure.condition_message(),
            generation,
        ),
        None => drop_seed_condition(conditions),
    }
}

/// **Pure.** Whether a previously-recorded `Seeded=False` reason is one of the
/// FAILURE reasons, as opposed to the park/progress ones.
///
/// The seeding-progress writer consults this so it leaves a recorded failure
/// standing instead of overwriting it with `Seeding` on every relaunch. Without
/// that, each ~2-minute retry cycle would rewrite the condition twice
/// (`<class>` → `Seeding` → `<class>`), making every cycle a fresh status
/// TRANSITION — and the failure Event and the
/// `kopiur_repository_seed_total{outcome="failed"}` increment are both gated on
/// exactly that, so a dead seed source would mint ~30 Events and ~30 counter
/// increments an hour instead of one per real change.
///
/// Keeping the failure reason visible is also the better report: "the last
/// attempt failed with X, and kopiur is retrying" beats "seeding", which is
/// what a bare relaunch would say.
pub(crate) fn seed_failure_recorded(
    conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> bool {
    conditions.iter().any(|c| {
        c.type_ == kopiur_api::consts::SEEDED_CONDITION
            && c.status == kopiur_api::gates::CONDITION_FALSE
            && kopiur_api::consts::SEED_FAILURE_REASONS.contains(&c.reason.as_str())
    })
}

/// The API-side [`SeedMode`] of a mover outcome. Exhaustive over the wire enum,
/// which is what keeps `status.seed.mode` and the metric label speaking the
/// same vocabulary as the CRD.
pub(crate) fn seed_mode_of(outcome: &SeedOutcome) -> SeedMode {
    match outcome.mode {
        kopiur_mover::workspec::SeedModeSpec::Blob => SeedMode::Blob,
        kopiur_mover::workspec::SeedModeSpec::Migrate => SeedMode::Migrate,
    }
}

/// **Pure.** Merge a `{"seed": {…}}` fold into an assembled status patch.
///
/// `status_patch` is built key-by-key before ONE `patch_status_if_changed`, so
/// two `status_patch["seed"] = …` statements would not merge — the second would
/// drop the first outright, silently. This is the same hazard the `parameters`
/// block in `finalize_bootstrap` documents, given a named helper because the
/// seed fold and any future one both have to respect it.
pub(crate) fn merge_seed_status(status_patch: &mut serde_json::Value, fold: &serde_json::Value) {
    let Some(seed) = fold.get("seed") else {
        return;
    };
    match status_patch.get_mut("seed") {
        Some(existing) => {
            if let (Some(existing), Some(add)) = (existing.as_object_mut(), seed.as_object()) {
                for (k, v) in add {
                    existing.insert(k.clone(), v.clone());
                }
            }
        }
        None => {
            status_patch["seed"] = seed.clone();
        }
    }
}

/// Count a FAILED seed on `kopiur_repository_seed_total` (#380), if a seed was
/// armed at all.
///
/// `mode` is read from the live `spec.seed` rather than from the mover's
/// outcome, because a failure deliberately carries none: a half-populated
/// outcome would read as a seed that partly worked. The mode is a property of
/// the source shape, so the spec is an honest source for it.
///
/// Called only from a GUARDED write's `wrote` branch, so a failure that keeps
/// being re-confirmed counts once per real transition, not once per requeue.
pub(crate) fn record_seed_failure<K: crate::metrics::Owned>(
    metrics: &crate::metrics::Metrics,
    seed: Option<&SeedSpec>,
    repo: &K,
    armed: bool,
) {
    let Some(seed) = seed.filter(|_| armed) else {
        return;
    };
    metrics.inc_repository_seed(
        repo,
        seed.from.mode(),
        crate::metrics::SeedOutcomeLabel::Failed,
    );
}
