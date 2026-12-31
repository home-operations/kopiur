//! **Pure** seed planning: per-side throttles, the mover seed op, the Job
//! limits, the reinitialize-then-seed plan, and the seed-attempt marker patch.

use kopiur_api::common::{MoverDefaults, Throttle};
use kopiur_api::seed::{SeedMode, SeedSource, SeedSpec, SeedStatus};
use kopiur_mover::repo_meta::{backend_to_repository_connect, direct_to_repository_connect};
use kopiur_mover::workspec::{
    SeedConnectSource, SeedMigrateSpec, SeedOpSpec, SeedRepositoryConnect, SeedSyncSpec,
};

use super::context::SeedSourceRepository;
use crate::error::Result;
use crate::io::{self};
use crate::jobs::JobLimits;

/// **Pure.** The per-CR override for ONE side of a migrate seed's copy, or
/// `None` when this seed caps nothing (blob mode included — `spec.seed.migrate`
/// is refused alongside `from.backend`, so the block cannot exist there).
///
/// Two named accessors rather than one indexed helper because the two sides are
/// two different repositories with two different failure modes, and a caller
/// that picked the wrong one would produce a run that caps the link it meant to
/// leave alone.
fn seed_source_throttle(seed: &SeedSpec) -> Option<&Throttle> {
    seed.migrate
        .as_ref()
        .and_then(|m| m.throttle.as_ref())
        .and_then(|t| t.source.as_ref())
}

/// The DESTINATION-side counterpart of [`seed_source_throttle`]: the override
/// for THIS repository, the one being seeded.
fn seed_destination_throttle(seed: &SeedSpec) -> Option<&Throttle> {
    seed.migrate
        .as_ref()
        .and_then(|m| m.throttle.as_ref())
        .and_then(|t| t.destination.as_ref())
}

/// **Pure.** The throttle a bootstrap work spec carries — the cap that lands on
/// every connection the bootstrap mover opens to THIS repository.
///
/// Ordinarily that is just this repository's own `moverDefaults.throttle`. While
/// a seed is ARMED it also picks up `spec.seed.migrate.throttle.destination`,
/// field by field: a seeding bootstrap's local connect is the write side of the
/// heaviest transfer kopiur performs, and `kopia snapshot migrate` has no speed
/// flags of its own, so the limits persisted into that connection's config are
/// the only cap it can honor.
///
/// Gated on `armed` deliberately. The destination override describes the SEED
/// RUN, not the repository; leaving it in force on every later connect to the
/// now-initialized repository would cap routine work with a number chosen for a
/// one-time copy. `armed == false` therefore reproduces the pre-#374 value byte
/// for byte.
pub(crate) fn seed_bootstrap_throttle(
    armed: bool,
    seed: Option<&SeedSpec>,
    defaults: Option<&MoverDefaults>,
) -> kopiur_mover::workspec::ThrottleSpec {
    io::merged_throttle(
        defaults,
        seed.filter(|_| armed).and_then(seed_destination_throttle),
    )
}

/// **Pure.** Build the mover's seed payload from `spec.seed`.
///
/// `blob_ca_bundle_pem` is the resolved `tls.caBundleRef` content of a BLOB
/// seed's inline backend — resolved by the async caller, exactly like the
/// repository's own bundle, because every kopia invocation carries its CA
/// inline. `source` is the resolved source repository for a MIGRATE seed (its
/// own CA rides `ResolvedRepository::ca_bundle_pem`).
///
/// Returns `None` when the pair is inconsistent — a migrate seed with no
/// resolved source. That state is unreachable from the caller (which resolves
/// or parks first) and is deliberately NOT a silent fallback: launching a seed
/// against a half-resolved source is the one mistake this whole feature exists
/// to avoid.
///
/// Exhaustive over [`SeedSource`]: a new source shape cannot compile until it
/// decides what the mover receives.
pub(crate) fn seed_op_for(
    seed: &SeedSpec,
    blob_ca_bundle_pem: Option<String>,
    source: Option<&SeedSourceRepository<'_>>,
    resume: bool,
) -> Result<Option<SeedOpSpec>> {
    // Resolved together with the source it belongs to, so the two can never
    // describe different repositories: kopia's limits are per CONNECTION, and
    // the replica's cap comes from the REPLICA's own `moverDefaults.throttle`
    // (overlaid field-wise by `spec.seed.migrate.throttle.source`) — never from
    // the repository being seeded. Blob mode caps its copy through `sync-to`'s
    // own speed flags instead, so it carries none.
    let (from, replica_throttle) = match (&seed.from, source) {
        (SeedSource::Backend(backend), _) => (
            SeedConnectSource::Backend(Box::new(direct_to_repository_connect(
                backend,
                blob_ca_bundle_pem,
            ))),
            Default::default(),
        ),
        (SeedSource::Repository(_), Some(src)) => (
            SeedConnectSource::Repository(Box::new(SeedRepositoryConnect {
                kind: src.kind.kind_str().to_string(),
                name: src.name.to_string(),
                namespace: src.repo.repo_namespace.clone(),
                connect: backend_to_repository_connect(
                    &src.repo.backend,
                    src.repo.ca_bundle_pem.clone(),
                )?,
            })),
            io::merged_throttle(src.repo.mover_defaults.as_ref(), seed_source_throttle(seed)),
        ),
        (SeedSource::Repository(_), None) => return Ok(None),
    };
    Ok(Some(SeedOpSpec {
        from,
        // ONE renderer for the source string. The controller resolves a migrate
        // reference's namespace before this point, so a mover-side rendering
        // would print `Repository/backups/nas` where the CRD-side one prints
        // `Repository/nas` — two spellings of one repository across status,
        // logs and the CLI.
        source_description: seed.from.describe(),
        sync: seed.sync.map(|s| SeedSyncSpec {
            parallel: s.parallel,
            max_download_speed_bytes_per_second: s.max_download_speed_bytes_per_second,
            max_upload_speed_bytes_per_second: s.max_upload_speed_bytes_per_second,
        }),
        migrate: seed.migrate.as_ref().map(|m| SeedMigrateSpec {
            parallel: m.parallel,
            latest_only: m.latest_only,
            policies: crate::snapshot_replication::policy_copy_mode_spec(m.policies),
        }),
        allow_empty_source: seed.allow_empty_source,
        resume,
        replica_throttle,
    }))
}

/// **Pure.** The bootstrap Job's limits when a seed is armed: the deadline from
/// `spec.seed.failurePolicy` (default 24h — a seed copies a whole repository
/// once, and the 120s a routine connect gets is orders of magnitude too short),
/// the backoff from the same block, and the repository's own TTL.
///
/// `armed == false` returns `base` untouched, so every non-seeding bootstrap —
/// including every later connect to the now-initialized repository — keeps the
/// short deadline byte-for-byte.
pub(crate) fn seed_job_limits(armed: bool, seed: Option<&SeedSpec>, base: JobLimits) -> JobLimits {
    let Some(seed) = seed.filter(|_| armed) else {
        return base;
    };
    JobLimits {
        active_deadline_seconds: Some(kopiur_api::seed::seed_active_deadline_seconds(seed)),
        backoff_limit: seed
            .failure_policy
            .as_ref()
            .and_then(|fp| fp.backoff_limit)
            .unwrap_or(base.backoff_limit),
        ttl_seconds_after_finished: base.ttl_seconds_after_finished,
    }
}

/// What a pass should do about `spec.seed`, once an acknowledged re-initialize
/// is in play (issue #435).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReinitSeedPlan {
    /// Arm the seed on this launch ([`kopiur_api::seed::seed_armed`]).
    pub armed: bool,
    /// RESUME an interrupted copy rather than starting a fresh one
    /// ([`kopiur_api::seed::seed_resume`]).
    pub resume: bool,
    /// Wipe `status.seed` with an explicit RFC 7386 null before stamping a new
    /// marker. Also the "pass `existing = None` to [`seed_marker_patch`]" flag —
    /// the two are the same question, and answering them separately is how a
    /// stale `seededAt` would survive into the new repository's marker.
    pub clear_status: bool,
}

/// **Pure.** Decide [`ReinitSeedPlan`] for one bootstrap pass.
///
/// For every ordinary pass (`reinit_requested == false`) this is exactly the
/// pre-#435 behavior: `seed_armed(spec.seed, unique_id)` and
/// `seed_resume(armed, status.seed)`, with nothing cleared.
///
/// On an acknowledged re-initialize all three answers change, and they change
/// for one reason: the backend this pass is about to write to is EMPTY, and the
/// `status.seed` sitting on the object describes a copy into a repository that
/// no longer exists.
///
/// * **armed** is computed as if `unique_id` were unset, because the pass IS a
///   first bootstrap by decree — otherwise a configured `spec.seed` would stay
///   the standing no-op it correctly is on a live repository, and the
///   re-initialized repository would come back empty instead of re-seeded.
/// * **resume** is forced `false`. `status.seed` is never cleared by the normal
///   flow, so a `startedAt` with no `seededAt` — an attempt that died against
///   the OLD repository — would otherwise make this "resume" a copy into storage
///   holding nothing it ever touched. A resuming migrate has no kopia-side
///   backstop (blob mode gets one from `sync-to`'s format-blob check), so this
///   guard is the only thing standing between that marker and a resumed copy.
/// * **clear_status** removes the stale marker outright, so the fresh one
///   `seed_marker_patch` writes cannot inherit `seededAt`/`snapshotCount` from
///   the copy into the destroyed repository.
pub(crate) fn reinit_seed_plan(
    seed: Option<&SeedSpec>,
    unique_id: Option<&str>,
    status_seed: Option<&SeedStatus>,
    reinit_requested: bool,
) -> ReinitSeedPlan {
    let armed = kopiur_api::seed::seed_armed(seed, if reinit_requested { None } else { unique_id });
    ReinitSeedPlan {
        armed,
        resume: !reinit_requested && kopiur_api::seed::seed_resume(armed, status_seed),
        clear_status: reinit_requested && status_seed.is_some(),
    }
}

/// **Pure.** The `status.seed` marker patch stamped BEFORE a seeding bootstrap
/// Job is created, or `None` when nothing would change.
///
/// `started_at` is preserved across attempts rather than restamped: the marker
/// is a fact about the FIRST attempt, and rewriting it every relaunch would
/// churn `resourceVersion` (re-triggering this reconciler through its own
/// primary watch) for no information gained. `mode`/`source` follow the live
/// spec so a repointed seed says what it is now attempting.
///
/// Deliberately carries **no conditions**: the launch path's status patch is
/// conditions-free, and adding one here would replace the whole conditions
/// array from a possibly-stale cached copy.
pub(crate) fn seed_marker_patch(
    existing: Option<&SeedStatus>,
    mode: SeedMode,
    source_description: &str,
    now: &str,
) -> Option<serde_json::Value> {
    // A repository whose seed already COMPLETED never gets a new attempt
    // marker. `seed_armed` should already have kept us away (a finished seed
    // pinned `status.uniqueId` in the same patch that stamped `seededAt`), but
    // this function and `kopiur_api::seed::seed_resume` read the same two
    // fields and must not be able to contradict each other: a marker stamped
    // over a completed seed would make `seededAt` and `startedAt` describe two
    // different attempts, and the next reconcile would have to guess which.
    if existing.is_some_and(|s| s.seeded_at.as_deref().is_some_and(|t| !t.is_empty())) {
        return None;
    }
    let started_at = existing
        .and_then(|s| s.started_at.as_deref())
        .filter(|s| !s.is_empty())
        .unwrap_or(now);
    let unchanged = existing.is_some_and(|s| {
        s.started_at.as_deref() == Some(started_at)
            && s.mode == Some(mode)
            && s.source.as_deref() == Some(source_description)
    });
    if unchanged {
        return None;
    }
    Some(serde_json::json!({
        "seed": {
            "startedAt": started_at,
            "mode": mode,
            "source": source_description,
        }
    }))
}
