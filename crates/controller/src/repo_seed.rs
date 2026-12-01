//! `spec.seed` — the controller half of seeding a brand-new repository from an
//! existing replica (issue #380).
//!
//! Shared by BOTH repository reconcilers, because everything here is identical
//! for a namespaced `Repository` and a cluster-scoped `ClusterRepository` once
//! the caller supplies the three namespaces that actually differ: the one the
//! bootstrap Job runs in, the one a namespace-less `seed.from.repository`
//! reference resolves in, and the one the seed backend's `tls.caBundleRef`
//! ConfigMap is read from. See [`SeedContext`].
//!
//! The load-bearing idea is the **seed-attempt marker**
//! (`kopiur_api::seed::SeedStatus::started_at`), stamped into `status.seed`
//! BEFORE a seeding bootstrap Job is created and never cleared. It is what
//! distinguishes "a seed this operator started did not finish" (resume the
//! copy) from "this backend was initialized by somebody else" (an ordinary
//! adoption, which keeps the no-clobber `AlreadyInitialized` no-op). A resuming
//! migrate re-runs `kopia snapshot migrate` into whatever repository is at the
//! backend and then re-stamps its maintenance owner, with no kopia-side
//! backstop — blob mode gets one for free, since `sync-to` refuses a
//! destination whose format blob differs from the source's — so the marker, and
//! nothing weaker, decides `resume`.

use k8s_openapi::api::core::v1::{EnvVar, EnvVarSource, SecretKeySelector};
use kube::api::Api;

use kopiur_api::backend::Backend;
use kopiur_api::common::{MoverDefaults, RepositoryKind, RepositoryRef, Throttle};
use kopiur_api::seed::{SeedMode, SeedSource, SeedSpec, SeedStatus};
use kopiur_mover::bootstrap::SeedOutcome;
use kopiur_mover::jobs::VolumeMountSpec;
use kopiur_mover::repo_meta::{
    backend_to_repository_connect, filesystem_repo_mount_source, filesystem_repo_path,
};
use kopiur_mover::workspec::{
    SeedConnectSource, SeedMigrateSpec, SeedOpSpec, SeedRepositoryConnect, SeedSyncSpec,
};

use crate::context::Context;
use crate::error::{Error, Result};
use crate::io::{self, ResolvedRepository};
use crate::jobs::{CredsEnvFrom, JobLimits};

/// The three namespaces (plus the owner) that are all a repository kind has to
/// supply for the seeding machinery to work on either kind.
pub(crate) struct SeedContext<'a> {
    /// Namespace the bootstrap Job runs in — where projected copies land and
    /// where every `envFrom` Secret must resolve.
    pub job_ns: &'a str,
    /// Namespace a `kind: Repository` seed reference with no explicit
    /// `namespace` resolves in: the repository's own for a namespaced
    /// `Repository`, the operator's for a cluster-scoped `ClusterRepository`
    /// (which has none) — the same rule its credential `secretRef`s follow.
    pub source_default_ns: &'a str,
    /// Referrer namespace for resolving a BLOB seed backend's
    /// `tls.caBundleRef` ConfigMap: `Some(namespace)` for a namespaced
    /// `Repository`, `None` for a `ClusterRepository` (which selects the
    /// operator-namespace arm of `io::resolve_backend_ca`).
    pub ca_referrer_ns: Option<&'a str>,
    /// The repository CR's own name (names the projected-Secret prefix and the
    /// park messages).
    pub name: &'a str,
    /// The repository CR's owner reference — carried by any projected copy, so
    /// GC reaps it with the repository.
    pub owner: k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference,
    /// Which repository kind is being seeded — the co-resident-Secret rule
    /// differs (a `ClusterRepository`'s seed Secret must pin NO namespace),
    /// and it labels the defensive re-validation's messages.
    pub kind: RepositoryKind,
    /// This repository's own backend, for the defensive re-validation (the
    /// bare-path and mount-collision rules compare the two sides).
    pub repo_backend: &'a Backend,
    /// This repository's access mode — `spec.seed` on a `ReadOnly` repository
    /// is refused (the seed could never complete).
    pub repo_mode: kopiur_api::common::RepositoryMode,
    /// This repository's `spec.create`, for the inert-format-knob rule.
    pub repo_create: Option<&'a kopiur_api::common::CreateBehavior>,
}

/// What the seed-arming pass decided.
///
/// Closed enum + exhaustive `match` at the two call sites: "launch a seeding
/// Job", "park and re-check", and "there is no seed" are three genuinely
/// different reconcile outcomes, and a fourth cannot be added without both
/// reconcilers answering for it.
pub(crate) enum SeedArming {
    /// No seed is armed — build the bootstrap exactly as before #380.
    NotArmed,
    /// The seed cannot run: write `Seeded=False` from this park's gate row with
    /// its message, then re-check. Nothing is launched.
    Park(SeedPark),
    /// Everything resolved: launch a seeding bootstrap Job with this payload.
    Armed(Box<ArmedSeed>),
}

/// A refusal to launch a seed, as a condition to write.
///
/// The gate row rides the decision rather than being fixed at the writer,
/// because the park arms do NOT share a reason: most of them mean "the source
/// is not usable yet" (`WaitingForSeedSource`), while a workload-identity
/// conflict between the two backends is a different problem with a different
/// fix. Carrying the row keeps the condition written FROM the registry
/// (`io::upsert_gate`), so the triple the CLI's doctor matches and the one
/// stamped here cannot drift.
pub(crate) struct SeedPark {
    /// The registry row this park's condition is written from.
    pub gate: &'static kopiur_api::gates::StructuralGate,
    /// The actionable park message (what is blocked / why / how to fix).
    pub message: String,
}

impl SeedPark {
    /// A park on the "the seed source is not usable (yet)" gate — the arms an
    /// operator fixes by changing the SOURCE side or the reference to it.
    fn source_not_usable(message: String) -> Self {
        Self {
            gate: &kopiur_api::gates::SEED_SOURCE_NOT_READY_GATE,
            message,
        }
    }
}

/// A fully-resolved seed, ready to ride a bootstrap Job.
pub(crate) struct ArmedSeed {
    /// The mover payload (`BootstrapRepositoryOp::seed`).
    pub op: SeedOpSpec,
    /// Which copy mechanism this is — for the marker, the metric and the logs.
    pub mode: SeedMode,
    /// `SeedSource::describe()`, the ONE rendering of the source that reaches
    /// `status.seed.source`, the mover's outcome and the Event.
    pub source_description: String,
    /// EXTRA `envFrom` entries for the seed source, all under
    /// `KOPIUR_SEED_` so its keys cannot collide with this repository's
    /// identically-named ambient ones.
    pub creds: Vec<CredsEnvFrom>,
    /// `KOPIUR_SEED_KOPIA_PASSWORD` (migrate mode only — a blob mirror shares
    /// this repository's own password by construction).
    pub extra_env: Vec<EnvVar>,
    /// A filesystem seed source's volume, carried in the Job builder's spare
    /// `source_volume` slot (the bootstrap's own `repo_volume` slot is taken).
    /// Admission guarantees the two mount paths differ.
    pub source_volume: Option<VolumeMountSpec>,
    /// The seed source's backend, so the Job's run identity is resolved against
    /// BOTH backends — one pod touches two of them, and a workload identity on
    /// either names the ServiceAccount the pod runs as.
    pub source_backend: Backend,
    /// How many source Secrets were projected cross-namespace this pass (for
    /// `kopiur_secrets_projected`).
    pub projected: u64,
}

/// The migrate-mode seed source, resolved. Kept as a struct so [`seed_op_for`]
/// stays pure and testable without a cluster.
pub(crate) struct SeedSourceRepository<'a> {
    /// The source's kind (drives the wire `kind` string).
    pub kind: RepositoryKind,
    /// The source CR's name.
    pub name: &'a str,
    /// The source's resolved backend/encryption/CA surface — and its
    /// `moverDefaults`, which is where the REPLICA side's throttle comes from
    /// (kopia's limits are per connection, so the replica's cap can only be the
    /// replica's own default, never the seeded repository's).
    pub repo: &'a ResolvedRepository,
}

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
) -> Option<SeedOpSpec> {
    // Resolved together with the source it belongs to, so the two can never
    // describe different repositories: kopia's limits are per CONNECTION, and
    // the replica's cap comes from the REPLICA's own `moverDefaults.throttle`
    // (overlaid field-wise by `spec.seed.migrate.throttle.source`) — never from
    // the repository being seeded. Blob mode caps its copy through `sync-to`'s
    // own speed flags instead, so it carries none.
    let (from, replica_throttle) = match (&seed.from, source) {
        (SeedSource::Backend(backend), _) => (
            SeedConnectSource::Backend(Box::new(backend_to_repository_connect(
                backend,
                blob_ca_bundle_pem,
            ))),
            Default::default(),
        ),
        (SeedSource::Repository(_), Some(src)) => (
            SeedConnectSource::Repository(Box::new(SeedRepositoryConnect {
                kind: io::repo_kind_str(src.kind).to_string(),
                name: src.name.to_string(),
                namespace: src.repo.repo_namespace.clone(),
                connect: backend_to_repository_connect(
                    &src.repo.backend,
                    src.repo.ca_bundle_pem.clone(),
                ),
            })),
            io::merged_throttle(src.repo.mover_defaults.as_ref(), seed_source_throttle(seed)),
        ),
        (SeedSource::Repository(_), None) => return None,
    };
    Some(SeedOpSpec {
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
    })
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
        let copied = outcome
            .snapshots_copied
            .or(outcome.snapshot_count)
            .unwrap_or(0);
        let message = format!(
            "seeded this repository from {} ({} mode); {copied} snapshot(s) present",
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

/// **Pure.** The message for the `Seeded=False`/`Seeding` progress condition
/// written while a seeding bootstrap Job is in flight.
pub(crate) fn seeding_message(source_description: &str, deadline_secs: i64) -> String {
    format!(
        "copying initial contents from {source_description}; phase stays Initializing \
         (Degraded while retrying) until done. Deadline {deadline_secs}s \
         (spec.seed.failurePolicy.activeDeadlineSeconds); see the bootstrap Job's logs for \
         progress."
    )
}

/// **Pure.** The park message when a migrate seed's SOURCE repository is
/// missing or not `Ready`.
pub(crate) fn waiting_for_seed_source_message(source_description: &str, why: &str) -> String {
    format!(
        "spec.seed source {source_description} can't be used: {why}. This repository \
         stays Pending until it can. Fix: get the source repository Ready, or point \
         spec.seed.from.repository at one that is."
    )
}

/// **Pure.** The park message for a migrate seed whose source is a BARE-PATH
/// filesystem repository.
///
/// Admission refuses a bare path for `seed.from.backend` and for the seeded
/// repository itself, but it cannot see through a `seed.from.repository`
/// reference to the source CR's backend — so this is the one bare-path arm that
/// has to be caught at reconcile time. It parks rather than launching because a
/// bare path is reachable only from the controller process: the seeding mover
/// would mount nothing, connect to a path that does not exist, and grind on
/// `SeedSourceNotFound` every two minutes forever.
pub(crate) fn bare_path_seed_source_message(source_description: &str, path: &str) -> String {
    format!(
        "spec.seed source {source_description} is a filesystem repository with no \
         `volume` (path `{path}`), which the seeding Job can't mount. Fix: give it a \
         `backend.filesystem.volume`, or seed from spec.seed.from.backend."
    )
}

/// **Pure.** Every refusal that can only be decided once a migrate seed's
/// SOURCE backend has been resolved from its `Repository`/`ClusterRepository`
/// reference.
///
/// All three of these rules ARE enforced at admission for a BLOB seed, where
/// the source backend is written inline and a spec-only validator can see it
/// (`validate_seed_blob_source` -> `SeedSourceSameAsRepository`,
/// `SeedMountPathCollision`, `validate_replication_auth`). A migrate seed hides
/// its source behind a reference admission cannot follow, so the same three
/// rules are re-applied here, against the resolved backend, using the SAME
/// shared helpers — the two arms of each rule cannot mean different things.
///
/// Extracted as a pure function so the decision (including WHICH gate row each
/// refusal parks on) is testable without a cluster; `arm_migrate_seed`
/// delegates and does nothing but turn `Some` into a park.
///
/// Order is deliberate, most-fundamental first: two backends that resolve to
/// the same storage are the same repository (so a shared filesystem path is a
/// consequence, not the problem), and only genuinely distinct repositories can
/// have a meaningful credential pairing.
pub(crate) fn migrate_source_backend_park(
    source_description: &str,
    local: &Backend,
    source: &Backend,
) -> Option<SeedPark> {
    use kopiur_api::validate::{
        AuthPairKind, replication_destination_differs, replication_filesystem_mount_collision,
        validate_replication_auth,
    };
    // 1. The source resolves to THIS repository's own storage. `repo_key`
    //    self-reference detection at admission is by CR NAME, so a second
    //    `Repository` CR over the same bucket/PVC sails through it — and a seed
    //    from it would read and write one location.
    if !replication_destination_differs(local, source) {
        return Some(SeedPark::source_not_usable(
            seed_source_same_storage_message(source_description, local),
        ));
    }
    // 2. Two DISTINCT filesystem repositories sharing one in-pod path. Both
    //    defaulting to `/repo` is the most probable authoring of a migrate
    //    seed, and the seeding Job mounts both — so without this the failure is
    //    a raw apiserver rejection of duplicate volumeMounts at Job-create
    //    time, with nothing on the CR to explain it.
    if let Some(path) = replication_filesystem_mount_collision(local, source) {
        return Some(SeedPark::source_not_usable(
            seed_mount_path_collision_message(source_description, &path),
        ));
    }
    // 3. The credentials cannot share one pod. Same argument order
    //    `validate_seed_blob_source` uses, which matters for the one-sided arms.
    if validate_replication_auth(local, source, AuthPairKind::Seed).is_err() {
        return Some(SeedPark {
            gate: &kopiur_api::gates::SEED_SOURCE_AUTH_CONFLICT_GATE,
            message: seed_source_auth_conflict_message(source_description, local, source),
        });
    }
    None
}

/// **Pure.** The park message for a migrate seed whose source repository
/// resolves to the SAME storage this repository is being created on.
fn seed_source_same_storage_message(source_description: &str, local: &Backend) -> String {
    format!(
        "spec.seed source {source_description} uses the same {kind} storage as this \
         repository. Fix: point spec.seed.from.repository at the repository holding the \
         history, or remove spec.seed.",
        kind = local.kind_str()
    )
}

/// **Pure.** The park message for a migrate seed whose source repository shares
/// this repository's in-pod filesystem `path`.
fn seed_mount_path_collision_message(source_description: &str, path: &str) -> String {
    format!(
        "spec.seed source {source_description} mounts at {path:?}, the same mountPath \
         as this repository. Fix: give one a different backend.filesystem.path (e.g. \
         /seed-source); this moves no data."
    )
}

/// **Pure.** The park message for a migrate seed whose LOCAL backend and
/// resolved SOURCE backend disagree on workload identity.
///
/// The VERDICT is `kopiur_api::validate::validate_replication_auth` — the same
/// function admission runs on a blob seed, so the two arms of the rule cannot
/// mean different things. Only the WORDING is rebuilt here, because this arm
/// has something admission cannot see: the seed source is a REFERENCE, so the
/// park has to name the `Repository`/`ClusterRepository` it resolved to before
/// any of this is actionable. It also names the federating ServiceAccount on
/// the one-sided arm, where the validator names neither.
fn seed_source_auth_conflict_message(
    source_description: &str,
    local_backend: &Backend,
    source_backend: &Backend,
) -> String {
    use kopiur_api::creds::backend_workload_identity;
    // Exhaustive over the four pairings. Only the middle three can reach here
    // (the validator accepts a no-identity pair outright, and a both-federated
    // pair only when the two ServiceAccounts already agree), but the fourth
    // arm still has to say something true rather than be an `unreachable!` in
    // a reconcile path.
    let detail = match (
        backend_workload_identity(local_backend),
        backend_workload_identity(source_backend),
    ) {
        (Some((a, _)), Some((b, _))) => format!(
            "this repository uses ServiceAccount {:?} and the source uses {:?}",
            a.service_account_name, b.service_account_name
        ),
        (Some((a, _)), None) => format!(
            "this repository uses workload identity {:?} but the source uses a static \
             credential Secret",
            a.service_account_name
        ),
        (None, Some((b, _))) => format!(
            "the source uses workload identity {:?} but this repository uses a static \
             credential Secret",
            b.service_account_name
        ),
        (None, None) => "the two backends need different identities".to_string(),
    };
    format!(
        "spec.seed from {source_description} can't run: the seeding pod runs as one \
         ServiceAccount, but {detail}. Fix: use the same auth.workloadIdentity ServiceAccount on \
         both, or give both static credential Secrets in the bootstrap Job's namespace (the \
         operator's namespace for a ClusterRepository)."
    )
}

/// Resolve everything a seeding bootstrap Job needs, or decide to park.
///
/// The IO half of the arming pass, shared by both repository kinds:
///
/// 1. blob mode — resolve the seed backend's `tls.caBundleRef` (every kopia
///    invocation carries its CA inline) and verify its credential Secret is in
///    the Job's namespace, loaded under `KOPIUR_SEED_`;
/// 2. migrate mode — resolve the source repository CR, gate on it being
///    `Ready`, resolve (and optionally project) its credential Secrets under
///    `KOPIUR_SEED_`, and put its kopia password on
///    `KOPIUR_SEED_KOPIA_PASSWORD`;
/// 3. either mode — mount a filesystem source's volume in the Job's spare
///    volume slot.
///
/// `resume` comes from the durable seed-attempt marker and nothing else (see
/// `kopiur_api::seed::seed_resume`); it is threaded through rather than
/// re-derived here so the decision has exactly one home.
pub(crate) async fn arm_seed(
    ctx: &Context,
    seed: Option<&SeedSpec>,
    armed: bool,
    resume: bool,
    sctx: &SeedContext<'_>,
) -> Result<SeedArming> {
    let Some(seed) = seed.filter(|_| armed) else {
        return Ok(SeedArming::NotArmed);
    };
    // Defensive re-validation — one validator, two callers (the admission
    // webhook and here). A seeding bootstrap is the one bootstrap that WRITES
    // to a second repository, so a CR that reached etcd with the webhook
    // disabled (or downgraded, or bypassed) must not get there on the strength
    // of a rule nobody re-checked. Scoped to the seed rules and gated on
    // `spec.seed` being present, so it is a no-op for every repository that
    // predates #380.
    let errs = kopiur_api::validate::validate_repository_seed(
        Some(seed),
        sctx.repo_backend,
        sctx.repo_mode,
        sctx.repo_create,
        sctx.kind,
    );
    if let Some(first) = errs.into_iter().next() {
        return Err(Error::Validation(first.to_string()));
    }
    let source_description = seed.from.describe();
    match &seed.from {
        SeedSource::Backend(backend) => {
            arm_blob_seed(ctx, seed, backend, &source_description, sctx, resume).await
        }
        SeedSource::Repository(rref) => {
            arm_migrate_seed(ctx, seed, rref, &source_description, sctx, resume).await
        }
    }
}

/// Blob mode: a bare mirror backend, copied with `kopia repository sync-to`.
/// The mirror shares THIS repository's kopia password by construction (the copy
/// inherits its format), so only the STORAGE credentials ride the seed prefix.
async fn arm_blob_seed(
    ctx: &Context,
    seed: &SeedSpec,
    backend: &Backend,
    source_description: &str,
    sctx: &SeedContext<'_>,
    resume: bool,
) -> Result<SeedArming> {
    // The seed backend is inline on THIS CR, so its `tls.caBundleRef` resolves
    // against the same namespace the repository's own backend does.
    let ca_bundle_pem = io::resolve_backend_ca(
        &ctx.client,
        backend,
        sctx.ca_referrer_ns,
        ctx.operator_namespace.as_deref(),
    )
    .await?;
    // Static credentials must already co-reside with the Job (`envFrom` is
    // namespace-local, and admission enforces the co-residency rule); a
    // workload-identity or filesystem source carries none.
    let mut creds = Vec::new();
    if let Some(secret) = io::backend_auth_secret_ref(backend) {
        let names = [secret.name.clone()];
        io::ensure_creds_present(
            &ctx.client,
            sctx.job_ns,
            &io::CredsContext {
                secret_names: &names,
                repo_kind: "spec.seed source backend",
                repo_name: sctx.name,
                repo_secret_namespace: secret.namespace.as_deref(),
            },
        )
        .await?;
        creds.push(CredsEnvFrom::prefixed(
            secret.name.clone(),
            kopiur_api::creds::SEED_ENV_PREFIX,
        ));
    }
    let Some(op) = seed_op_for(seed, ca_bundle_pem, None, resume) else {
        return Err(Error::Invariant(
            "blob seed produced no mover payload (a kopiur bug)".into(),
        ));
    };
    Ok(SeedArming::Armed(Box::new(ArmedSeed {
        op,
        mode: SeedMode::Blob,
        source_description: source_description.to_string(),
        creds,
        extra_env: Vec::new(),
        source_volume: seed_source_volume(backend),
        source_backend: backend.clone(),
        projected: 0,
    })))
}

/// Migrate mode: another repository CR, copied with `kopia snapshot migrate`.
/// Two independently-encrypted repositories, so the source needs its OWN kopia
/// password (`KOPIUR_SEED_KOPIA_PASSWORD`) on top of its storage credentials.
async fn arm_migrate_seed(
    ctx: &Context,
    seed: &SeedSpec,
    rref: &RepositoryRef,
    source_description: &str,
    sctx: &SeedContext<'_>,
    resume: bool,
) -> Result<SeedArming> {
    // Missing and not-Ready are ONE park, deliberately: both are "the source is
    // not usable yet", both clear the same way, and a repository that is being
    // applied alongside this one passes through the first on its way to the
    // second.
    // Tenancy (#677): a namespaced Repository seeding from a ClusterRepository is
    // a consumer of it (the same gate admission applies to
    // `spec.seed.from.repository`); a cluster-scoped seeder is not gated.
    if let Some(consumer_ns) = sctx.ca_referrer_ns {
        match io::ensure_consumer_tenancy(ctx, rref, consumer_ns).await {
            Ok(()) => {}
            Err(Error::MissingDependency(_)) => {
                return Ok(SeedArming::Park(SeedPark::source_not_usable(
                    waiting_for_seed_source_message(source_description, "it does not exist (yet)"),
                )));
            }
            Err(e) => return Err(e),
        }
    }
    let source = match io::resolve_repository_ref_cached(ctx, rref, sctx.source_default_ns).await {
        Ok(s) => s,
        Err(Error::MissingDependency(_)) => {
            return Ok(SeedArming::Park(SeedPark::source_not_usable(
                waiting_for_seed_source_message(source_description, "it does not exist (yet)"),
            )));
        }
        Err(e) => return Err(e),
    };
    // #689: a SUSPENDED source repository is not usable either — suspend
    // pauses all work against it, seeding reads included.
    match io::repository_availability_cached(ctx, rref, sctx.source_default_ns).await? {
        io::RepositoryAvailability::Available => {}
        io::RepositoryAvailability::NotReady => {
            return Ok(SeedArming::Park(SeedPark::source_not_usable(
                waiting_for_seed_source_message(source_description, "it is not Ready"),
            )));
        }
        io::RepositoryAvailability::Suspended => {
            return Ok(SeedArming::Park(SeedPark::source_not_usable(
                waiting_for_seed_source_message(
                    source_description,
                    "it is suspended (spec.suspend: true); unsuspend it to seed from it",
                ),
            )));
        }
    }
    // The one bare-path arm admission cannot see: it would have to read the
    // SOURCE CR to know its backend shape.
    if let Some(path) = filesystem_repo_path(&source.backend)
        && filesystem_repo_mount_source(&source.backend).is_none()
    {
        return Ok(SeedArming::Park(SeedPark::source_not_usable(
            bare_path_seed_source_message(source_description, &path),
        )));
    }
    // The three rules admission enforces on a BLOB seed but cannot reach
    // through a repository REFERENCE: same storage, a shared in-pod filesystem
    // path, and a credential pairing that cannot share one pod. Decided by one
    // pure function so the gate row each refusal parks on is testable.
    if let Some(park) =
        migrate_source_backend_park(source_description, sctx.repo_backend, &source.backend)
    {
        return Ok(SeedArming::Park(park));
    }
    let consumer_enabled = seed
        .credential_projection
        .as_ref()
        .is_some_and(|p| p.enabled);
    let creds = io::resolve_mover_creds_for(
        &ctx.client,
        sctx.job_ns,
        &io::CredsPrefix::seed(sctx.name),
        &sctx.owner,
        &source,
        consumer_enabled,
        io::repo_kind_str(rref.kind),
        &rref.name,
    )
    .await?;
    // Belt-and-braces before launching a Job that would otherwise hang on a
    // missing-Secret `envFrom` (the resolved names: verbatim, or the projected
    // copies' names when projection renamed them).
    io::ensure_creds_present(
        &ctx.client,
        sctx.job_ns,
        &io::CredsContext {
            secret_names: &creds.names,
            repo_kind: io::repo_kind_str(rref.kind),
            repo_name: &rref.name,
            repo_secret_namespace: source.encryption.password_secret_ref.namespace.as_deref(),
        },
    )
    .await?;
    let extra_env = vec![seed_password_env(&creds.names, &source)?];
    let source_repo = SeedSourceRepository {
        kind: rref.kind,
        name: &rref.name,
        repo: &source,
    };
    let Some(op) = seed_op_for(seed, None, Some(&source_repo), resume) else {
        return Err(Error::Invariant(
            "migrate seed produced no mover payload (a kopiur bug)".into(),
        ));
    };
    let source_volume = seed_source_volume(&source.backend);
    Ok(SeedArming::Armed(Box::new(ArmedSeed {
        op,
        mode: SeedMode::Migrate,
        source_description: source_description.to_string(),
        creds: creds
            .names
            .into_iter()
            .map(|n| CredsEnvFrom::prefixed(n, kopiur_api::creds::SEED_ENV_PREFIX))
            .collect(),
        extra_env,
        source_volume,
        source_backend: source.backend.clone(),
        projected: creds.projected,
    })))
}

/// A filesystem seed source's volume, mounted read-only at its own path. Object
/// stores reach the backend over the network and mount nothing; a bare path
/// never reaches here (admission refuses it for a backend source, and
/// [`arm_migrate_seed`] parks on it for a repository source).
///
/// Read-only because seeding never writes to the source, in either mode —
/// `sync-to` pushes FROM the connected source, and `snapshot migrate` reads it.
fn seed_source_volume(backend: &Backend) -> Option<VolumeMountSpec> {
    filesystem_repo_mount_source(backend).map(|source| VolumeMountSpec {
        source,
        mount_path: filesystem_repo_path(backend).unwrap_or_default(),
        // Derived from the access the mover connects the seed source with, never
        // a literal (see `RepositoryAccess`).
        read_only: kopiur_mover::workspec::SeedOpSpec::SOURCE_ACCESS.mounts_read_only(),
    })
}

/// **Pure.** The `KOPIUR_SEED_KOPIA_PASSWORD` Job env var: a
/// `valueFrom.secretKeyRef` on the RESOLVED source password Secret (the
/// projected copy's name when projection renamed it), so the plaintext never
/// rides the Job spec.
///
/// Index 0 is the password ref: `io::mover_creds_secret_refs` yields it FIRST
/// (order-stable, pinned by its own tests) and `resolve_mover_creds` preserves
/// ref order — the same contract `snapshot_replication::dest_password_ref`
/// relies on.
fn seed_password_env(resolved_names: &[String], source: &ResolvedRepository) -> Result<EnvVar> {
    let name = resolved_names.first().cloned().ok_or_else(|| {
        Error::Invariant("no seed source credential Secret was resolved (a kopiur bug)".into())
    })?;
    let key = source
        .encryption
        .password_secret_ref
        .key
        .clone()
        .unwrap_or_else(|| io::DEFAULT_PASSWORD_KEY.to_string());
    Ok(EnvVar {
        name: kopiur_api::creds::SEED_KOPIA_PASSWORD_ENV.to_string(),
        value: None,
        value_from: Some(EnvVarSource {
            secret_key_ref: Some(SecretKeySelector {
                name,
                key,
                optional: Some(false),
            }),
            ..Default::default()
        }),
    })
}

/// Reap the projected copies of a migrate seed's SOURCE credentials, once the
/// seeding Job can no longer read them (the seed finalized, either way).
///
/// Best-effort and idempotent, like every other projection reap: it runs
/// unconditionally on a finalized seed rather than only when projection was
/// opted in, so a copy left behind by a since-disabled opt-in is still cleaned
/// up. Never fails the reconcile.
pub(crate) async fn reap_seed_projection(
    ctx: &Context,
    job_ns: &str,
    repo_name: &str,
    owner_uid: &str,
) {
    let secrets: Api<k8s_openapi::api::core::v1::Secret> =
        Api::namespaced(ctx.client.clone(), job_ns);
    let prefix = io::CredsPrefix::seed(repo_name);
    let outcome = io::reap_projection(&secrets, &prefix, owner_uid, job_ns, "seed finished").await;
    if outcome.deleted > 0 {
        tracing::info!(
            repo = %repo_name,
            deleted = outcome.deleted,
            "reaped projected seed-source credential copies"
        );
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
pub(crate) fn record_seed_failure(
    metrics: &crate::metrics::Metrics,
    seed: Option<&SeedSpec>,
    kind: &str,
    ns: &str,
    name: &str,
    armed: bool,
) {
    let Some(seed) = seed.filter(|_| armed) else {
        return;
    };
    metrics.inc_repository_seed(
        kind,
        ns,
        name,
        seed.from.mode(),
        crate::metrics::SeedOutcomeLabel::Failed,
    );
}

#[cfg(test)]
mod tests;
