//! Repository index-blob health (ADR-0005 §13).
//!
//! kopia's content index is a set of "index blobs" that periodic maintenance
//! compacts. When maintenance stops keeping up — most often because a stale
//! maintenance-lease owner makes every run yield (see
//! `kopiur_mover::workspec::maintenance_restamp_target`) — the index-blob count
//! climbs unbounded and kopia eventually warns "Found too many index blobs (N)",
//! after which backups degrade.
//!
//! The bootstrap mover (and the in-process filesystem path) report the count via
//! `BootstrapResult.index_blob_count`. This module turns that count into a
//! non-blocking `IndexBlobHealth` condition + a one-shot Warning event when the
//! count crosses `spec.health.indexBlobWarnThreshold`. It is **informational**:
//! the repository stays `Ready`, so GitOps health gates are not tripped — too
//! many index blobs is a degradation, not an outage.

use chrono::{DateTime, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;

use kopiur_api::RepositoryPhase;
use kopiur_api::repository::{ProbeOnFailure, RepositoryHealthStatus, StorageStats};

use crate::consts::{
    BACKEND_REACHABLE_CONDITION, BACKEND_REACHABLE_REASON, BACKEND_UNREACHABLE_REASON,
    BOOTSTRAP_DEADLINE_EXCEEDED_REASON, CHECK_BACKEND_ACTION, INDEX_BLOB_HEALTH_CONDITION,
    PROBE_DEADLINE_EXCEEDED_REASON, RAISE_BOOTSTRAP_DEADLINE_ACTION,
    REPOSITORY_BOOTSTRAPPED_CONDITION, REPOSITORY_VANISHED_REASON, VERIFY_BACKEND_ACTION,
};
use crate::io;

/// Machine reason on the `IndexBlobHealth` condition (and the Warning event) when
/// the count is over threshold.
pub const TOO_MANY_INDEX_BLOBS_REASON: &str = "TooManyIndexBlobs";
/// Remediation `action` carried on the Warning event.
pub const ENSURE_MAINTENANCE_ACTION: &str = "EnsureMaintenance";

/// Event reason when `kopia repository set-parameters` was asked for and did not apply
/// (#258). The apply is best-effort by design — a bad parameter must not fail an otherwise
/// healthy repository — so this event is how the user finds out at all; without it the only
/// evidence is a `status.parameters.epoch` that quietly disagrees with `spec`.
pub const EPOCH_PARAMETERS_NOT_APPLIED_REASON: &str = "EpochParametersNotApplied";
/// Remediation label for [`EPOCH_PARAMETERS_NOT_APPLIED_REASON`].
///
/// "Fix" means "bring the declared values inside kopia's own ranges", and since #458 the
/// admission webhook enforces those ranges up front
/// (`kopiur_api::validate::validate_repository_parameters`), so a CR that reaches this event
/// is one that was admitted before the floors existed, or one whose repository disagrees
/// with the floors for a reason kopiur cannot see at admission time. The floors:
/// `minDuration` >= `10m` and >= 3x `refreshFrequency` (kopia's `20m` default when none is
/// declared — so `10m` alone never applies and `60m` is the smallest self-sufficient value);
/// `refreshFrequency` <= `80m` (kopia needs `cleanupSafetyMargin >= 3x` it, and that margin
/// is stuck at kopia's `4h` default); `advanceOnCount` >= `10`; `advanceOnSizeMiB` >= `1`;
/// `checkpointFrequency` >= `1`; `deleteParallelism` >= `1`.
///
/// Worth naming here because of HOW kopia fails: `set-parameters` merges the declared flags
/// into the repository's existing parameters and validates the whole resulting set, so one
/// out-of-range value refuses the entire call — the event means every parameter in that
/// apply was discarded, not just the offending one.
pub const FIX_EPOCH_PARAMETERS_ACTION: &str = "FixEpochParameters";

/// Machine reason when the count is within threshold.
pub const INDEX_BLOBS_HEALTHY_REASON: &str = "Healthy";

/// The classification of an index-blob count against its threshold. A closed enum
/// so callers `match` exhaustively (CLAUDE.md "type-safety end-to-end").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexBlobHealth {
    /// Count is within the configured threshold (or the warning is disabled).
    Healthy,
    /// Count exceeds the threshold — maintenance isn't compacting fast enough.
    TooMany {
        /// Observed index-blob count.
        count: i64,
        /// The configured threshold it exceeded.
        threshold: i64,
    },
}

/// Classify `count` against `threshold`. A `threshold` of `0` (the documented
/// disable sentinel) — or any non-positive value — means "never warn". Otherwise
/// the count must be strictly **above** the threshold to be unhealthy (the
/// threshold is "the count above which we warn").
///
/// ```
/// use kopiur_controller::health::{classify_index_blob_health, IndexBlobHealth};
///
/// assert_eq!(classify_index_blob_health(500, 1000), IndexBlobHealth::Healthy);
/// assert_eq!(classify_index_blob_health(1000, 1000), IndexBlobHealth::Healthy); // not strictly above
/// assert_eq!(
///     classify_index_blob_health(1448, 1000),
///     IndexBlobHealth::TooMany { count: 1448, threshold: 1000 }
/// );
/// // 0 disables the warning entirely, even for a huge count.
/// assert_eq!(classify_index_blob_health(99999, 0), IndexBlobHealth::Healthy);
/// ```
pub fn classify_index_blob_health(count: i64, threshold: i64) -> IndexBlobHealth {
    if threshold > 0 && count > threshold {
        IndexBlobHealth::TooMany { count, threshold }
    } else {
        IndexBlobHealth::Healthy
    }
}

/// The freshest index-blob observation available for a repository, as picked by
/// [`newest_index_blob_observation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexBlobObservation<'a> {
    /// The count to report and to classify against the warn threshold.
    pub count: i64,
    /// When it was observed, when that is known. `None` only for a pre-#458
    /// repository status that carries a count with no timestamp — there is
    /// nothing to stamp, so the caller writes the count alone.
    pub observed_at: Option<&'a str>,
}

/// Pick the fresher of a repository's own index-blob count and the recount a
/// maintenance run took right after compacting.
///
/// Why this comparison exists: the repository's count is written only by the
/// bootstrap path, which runs on the catalog cadence. Compaction happens during
/// *maintenance*, so between bootstraps the `IndexBlobHealth` warning kept
/// quoting a pre-compaction number — thousands of blobs — long after real
/// compaction had fixed it (#458). The post-run recount is the fresher truth,
/// but only when it genuinely is newer: a bootstrap that ran *after* the last
/// maintenance has the better number, and adopting the older one would move the
/// count backwards.
///
/// Ordering rules, in full:
///
/// * neither observation → `None` (nothing to report; never a zero count);
/// * one observation → that one;
/// * both, and the recount is strictly newer → the recount;
/// * both, and the repository's is newer or equal → the repository's. Equal
///   timestamps resolve to the repository's so a steady state re-writes the
///   value it already holds, which `patch_status_if_changed` skips (no
///   self-triggered reconcile loop);
/// * the repository has a count but NO timestamp (pre-#458 status) → the
///   recount, because a stamped observation beats one of unknown age. The write
///   then adds the missing stamp, so this resolves once rather than flapping;
/// * an unparseable timestamp on either side loses. It cannot be *proven*
///   newer, and a count that moves on the strength of a malformed timestamp is
///   worse than a stale one.
///
/// ```
/// use kopiur_controller::health::newest_index_blob_observation;
///
/// // The recount after maintenance wins over an older bootstrap count.
/// let obs = newest_index_blob_observation(
///     Some((8000, Some("2026-06-01T00:00:00Z"))),
///     Some((312, "2026-06-02T09:30:00Z")),
/// )
/// .expect("an observation");
/// assert_eq!(obs.count, 312);
/// assert_eq!(obs.observed_at, Some("2026-06-02T09:30:00Z"));
///
/// // ...but a bootstrap that ran later keeps its own.
/// let obs = newest_index_blob_observation(
///     Some((900, Some("2026-06-03T00:00:00Z"))),
///     Some((312, "2026-06-02T09:30:00Z")),
/// )
/// .expect("an observation");
/// assert_eq!(obs.count, 900);
///
/// // No maintenance recount in the store (a namespaced install whose
/// // ClusterRepository keeps its Maintenance elsewhere): the bootstrap value
/// // stands, untouched.
/// let obs = newest_index_blob_observation(Some((8000, None)), None).expect("an observation");
/// assert_eq!(obs.count, 8000);
/// assert_eq!(obs.observed_at, None);
///
/// assert!(newest_index_blob_observation(None, None).is_none());
/// ```
pub fn newest_index_blob_observation<'a>(
    repo: Option<(i64, Option<&'a str>)>,
    maint: Option<(i64, &'a str)>,
) -> Option<IndexBlobObservation<'a>> {
    let from_maint = |(count, observed_at): (i64, &'a str)| IndexBlobObservation {
        count,
        observed_at: Some(observed_at),
    };
    let from_repo =
        |(count, observed_at): (i64, Option<&'a str>)| IndexBlobObservation { count, observed_at };
    match (repo, maint) {
        (None, None) => None,
        (None, Some(m)) => Some(from_maint(m)),
        (Some(r), None) => Some(from_repo(r)),
        (Some(r), Some(m)) => {
            let newer = match (r.1.and_then(parse_rfc3339), parse_rfc3339(m.1)) {
                // Both stamped: strictly newer wins, ties go to the repository.
                (Some(repo_at), Some(maint_at)) => maint_at > repo_at,
                // The repository's count is of unknown age; a stamped recount
                // beats it.
                (None, Some(_)) => true,
                // The recount cannot be proven newer.
                (_, None) => false,
            };
            Some(if newer { from_maint(m) } else { from_repo(r) })
        }
    }
}

/// Everything the steady-state index-blob fold produces: the conditions to
/// patch, the Warning event to publish on a transition, and the
/// `storageStats` sub-object to merge (`None` when there is no observation at
/// all, so the patch stays a pure conditions write).
pub struct IndexBlobRecountFold {
    /// Conditions with `IndexBlobHealth` upserted, or `existing` untouched when
    /// there was nothing to observe.
    pub conditions: Vec<Condition>,
    /// `Some` only on the transition into unhealthy.
    pub event: Option<IndexBlobWarning>,
    /// Partial `storageStats` to merge: `indexBlobCount`, plus
    /// `indexBlobCountAt` when the winning observation is stamped. A merge
    /// patch, so `snapshotCount` and the rest survive.
    pub storage_stats: Option<serde_json::Value>,
}

impl IndexBlobRecountFold {
    /// The steady-state status patch this fold implies: the folded conditions,
    /// plus the partial `storageStats` when there was anything to observe.
    ///
    /// Assembling it here rather than at each call site is deliberate. The
    /// `Repository` and `ClusterRepository` steady-state arms are hand-written
    /// twins, and a patch built independently in each is exactly where a
    /// copy/paste divergence hides — one arm folding the conditions but
    /// forgetting the `storageStats`, or restating the whole `storageStats` and
    /// wiping `snapshotCount`. One implementation, one test.
    ///
    /// The conditions go in whole because a status patch REPLACES the
    /// conditions array; there is no partial condition write.
    pub fn status_patch(&self) -> serde_json::Value {
        let mut patch = serde_json::json!({ "conditions": self.conditions });
        if let Some(storage_stats) = &self.storage_stats {
            patch["storageStats"] = storage_stats.clone();
        }
        patch
    }
}

/// Fold the freshest index-blob observation — the repository's own or a
/// post-maintenance recount, whichever is newer — into conditions and a
/// `storageStats` patch.
///
/// This is the whole of #458(e) as a pure function: `recount` is
/// [`kopiur_api::maintenance::ObservedIndexBlobs`] as `(count, observed_at)`,
/// read from the shared informer store by
/// [`crate::io::maintenance::observed_index_blobs`]. `None` there means "no
/// recount available" — an unsynced cache, or a covering `Maintenance` that a
/// namespace-scoped informer genuinely cannot see — and MUST leave the
/// repository's own count standing rather than zero it.
///
/// Writing the winner back unconditionally is deliberate: when the winner is the
/// value the repository already holds, the resulting patch is byte-identical and
/// `crate::io::patch_status_if_changed` skips it, so the steady state stays a
/// no-op instead of a reconcile hot-loop.
pub fn fold_index_blob_recount(
    existing: Vec<Condition>,
    stats: Option<&StorageStats>,
    recount: Option<(i64, &str)>,
    threshold: i64,
    generation: Option<i64>,
) -> IndexBlobRecountFold {
    let Some(observation) =
        newest_index_blob_observation(prior_index_blob_observation(stats), recount)
    else {
        return IndexBlobRecountFold {
            conditions: existing,
            event: None,
            storage_stats: None,
        };
    };
    let upd = reconcile_index_blob_health(&existing, observation.count, threshold, generation);
    let mut storage_stats = serde_json::json!({ "indexBlobCount": observation.count });
    if let Some(observed_at) = observation.observed_at {
        storage_stats["indexBlobCountAt"] = serde_json::json!(observed_at);
    }
    IndexBlobRecountFold {
        conditions: upd.conditions,
        event: upd.event,
        storage_stats: Some(storage_stats),
    }
}

/// A repository's own index-blob observation, read off its `storageStats`, in
/// the `(count, observedAt)` shape [`newest_index_blob_observation`] takes.
///
/// `index_blob_count_at` is `None` on a status written before #458 — the count
/// is then of unknown age, which the comparison handles explicitly.
pub fn prior_index_blob_observation(stats: Option<&StorageStats>) -> Option<(i64, Option<&str>)> {
    let stats = stats?;
    Some((
        stats.index_blob_count?,
        stats.index_blob_count_at.as_deref(),
    ))
}

/// The timestamp to record beside a freshly-observed index-blob count.
///
/// Reuses the prior stamp when the count is **unchanged**, so a pass that
/// re-observes the same number produces a byte-identical status and
/// `patch_status_if_changed` skips the write. That guard is not cosmetic: the
/// in-process filesystem arm re-counts on EVERY reconcile, and a status that
/// always changes bumps `resourceVersion`, wakes the watch and re-triggers the
/// reconcile in a tight loop. A new stamp is minted only when the count moved
/// (or when there is no stamp yet, i.e. a status written before #458), which
/// makes the recorded meaning "when this count was first observed at this
/// value" — deliberately conservative, since the only thing it is compared
/// against is a post-maintenance recount that should win any tie.
///
/// ```
/// use kopiur_controller::health::index_blob_count_stamp;
///
/// // Unchanged count keeps its stamp (so the status patch is a no-op).
/// assert_eq!(
///     index_blob_count_stamp(Some(312), Some("2026-06-01T00:00:00Z"), 312, "2026-06-02T00:00:00Z"),
///     "2026-06-01T00:00:00Z"
/// );
/// // A changed count is a new observation.
/// assert_eq!(
///     index_blob_count_stamp(Some(8000), Some("2026-06-01T00:00:00Z"), 312, "2026-06-02T00:00:00Z"),
///     "2026-06-02T00:00:00Z"
/// );
/// // A pre-#458 status carries a count and no stamp: supply one.
/// assert_eq!(
///     index_blob_count_stamp(Some(312), None, 312, "2026-06-02T00:00:00Z"),
///     "2026-06-02T00:00:00Z"
/// );
/// ```
pub fn index_blob_count_stamp(
    prior_count: Option<i64>,
    prior_at: Option<&str>,
    count: i64,
    observed_at: &str,
) -> String {
    match (prior_count, prior_at) {
        (Some(prior), Some(at)) if prior == count => at.to_string(),
        _ => observed_at.to_string(),
    }
}

/// Parse an RFC3339 instant, discarding a malformed one. Used only where an
/// unparseable timestamp must lose a comparison rather than abort a reconcile.
fn parse_rfc3339(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// The outcome of folding the index-blob count into a repository's conditions:
/// the updated condition array (always — to fold into the next status patch) and,
/// when the repository *transitioned* into the unhealthy state on this reconcile,
/// the `(reason, action, message)` of the Warning event to publish.
pub struct IndexBlobHealthUpdate {
    /// Conditions with `IndexBlobHealth` upserted in place (order-stable).
    pub conditions: Vec<Condition>,
    /// `Some` only on the transition into unhealthy, so the event fires once per
    /// episode rather than on every reconcile.
    pub event: Option<IndexBlobWarning>,
}

/// A Warning event to publish: machine `reason`, remediation `action`, human `message`.
pub struct IndexBlobWarning {
    /// Machine-readable reason (e.g. `TooManyIndexBlobs`).
    pub reason: &'static str,
    /// Remediation hint carried as the event `action`.
    pub action: &'static str,
    /// Human-readable message for `kubectl describe`.
    pub message: String,
}

/// Reconcile the `IndexBlobHealth` condition for a count of `count` index blobs
/// against `threshold`, starting from the repository's `existing` conditions.
///
/// Pure (no I/O), so it is unit-tested directly and shared by the namespaced
/// `Repository` and the `ClusterRepository` reconcilers. The caller folds
/// [`IndexBlobHealthUpdate::conditions`] into its status patch and, if
/// [`IndexBlobHealthUpdate::event`] is `Some`, publishes it via
/// [`io::publish_warning_event`].
pub fn reconcile_index_blob_health(
    existing: &[Condition],
    count: i64,
    threshold: i64,
    generation: Option<i64>,
) -> IndexBlobHealthUpdate {
    // Was the repository already flagged unhealthy? Used to fire the event only on
    // the transition, not on every requeue while it stays unhealthy.
    let prior_unhealthy = existing
        .iter()
        .find(|c| c.type_ == INDEX_BLOB_HEALTH_CONDITION)
        .is_some_and(|c| c.status == "False");

    match classify_index_blob_health(count, threshold) {
        IndexBlobHealth::TooMany { count, threshold } => {
            // Three remedies, in the order they are usually the answer. The epoch one is
            // last but is the fix when maintenance is demonstrably running and the count
            // still will not fall: kopia cannot compact an index blob until its epoch
            // closes, an epoch cannot close before `minDuration` (24h by default) no matter
            // how many blobs pile up, and compaction then trails two epochs behind. A fleet
            // producing tens of blobs an hour is therefore held at thousands of uncompacted
            // blobs by the gate alone — no maintenance schedule can help, which is exactly
            // the dead end #258 was reported from.
            let message = format!(
                "repository has {count} content-index blobs (threshold {threshold}); maintenance \
                 is not compacting them. Fix: make sure maintenance runs (if it is stuck on a \
                 stale lease, set spec.maintenance.takeoverPolicy: Force once). If it is \
                 running, lower spec.parameters.epoch.minDuration (e.g. 6h). To silence, raise \
                 spec.health.indexBlobWarnThreshold or set it to 0."
            );
            let conditions = io::upsert_condition(
                existing,
                INDEX_BLOB_HEALTH_CONDITION,
                false,
                TOO_MANY_INDEX_BLOBS_REASON,
                &message,
                generation,
            );
            let event = (!prior_unhealthy).then_some(IndexBlobWarning {
                reason: TOO_MANY_INDEX_BLOBS_REASON,
                action: ENSURE_MAINTENANCE_ACTION,
                message,
            });
            IndexBlobHealthUpdate { conditions, event }
        }
        IndexBlobHealth::Healthy => {
            let conditions = io::upsert_condition(
                existing,
                INDEX_BLOB_HEALTH_CONDITION,
                true,
                INDEX_BLOBS_HEALTHY_REASON,
                "content-index blob count is within the configured threshold",
                generation,
            );
            IndexBlobHealthUpdate {
                conditions,
                event: None,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Backend health probe (`spec.health.probe`) — default-on since #345.
//
// Part A (always-on safety invariant) + Part B (the periodic probe).
// A vanished/unreachable backend is surfaced as the `BackendReachable`
// condition + a Warning event; what happens past `failureThreshold` is the
// spec's `onFailure` policy (default `Degrade` — the circuit breaker moves the
// repository to `Degraded` and pauses backups until a re-connect succeeds;
// `Alert` keeps the pre-#345 alert-only contract). NEVER an auto-recreate,
// under either policy.
// ---------------------------------------------------------------------------

/// **Part A — the data-safety invariant.** WHY a bootstrap may (or may not)
/// create a kopia repository at the backend.
///
/// kopiur auto-creates a kopia repository ONLY on the very first bootstrap. Once
/// a repository has reached `Ready` it carries a pinned `status.uniqueId`
/// forever, so a later connect failure (a wiped or unreachable backend) must
/// NEVER be "fixed" by silently creating a fresh empty repository over it — that
/// destroys restorability. Re-creation of a once-good repository is a deliberate
/// human action, spelled
/// [`kopiur_api::consts::ALLOW_REINITIALIZE_ANNOTATION`].
///
/// The typed replacement for the old fused `spec_enabled && unique_id.is_none()`
/// bool (issue #435). The bool answered "may I create?" but threw away the
/// reason, so the mover could only ever say "set `spec.create.enabled: true`" —
/// wrong, and actively misleading, for the user whose bucket was deleted after
/// the repository had been `Ready` with `create.enabled: true` all along.
///
/// **This enum is not, on its own, a create permission.** It knows nothing about
/// the phase, and `Allowed { via_reinit_ack: true }` on a `Ready` repository must
/// NOT create (review C1 — a standing ack would otherwise let an ordinary health
/// probe re-create a wiped backend and freeze the old id). Every create decision
/// goes through [`effective_create`], which folds in `reinit_requested`. There is
/// deliberately no `pub` helper that answers "may create?" without the phase.
///
/// Exhaustive on purpose: every create site matches it, so a new blocking reason
/// cannot be added without every message deciding what to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateGate {
    /// Create is permitted: the spec opted in AND either this repository was
    /// never bootstrapped, or a valid re-initialize ack is present.
    Allowed {
        /// `true` when the ONLY reason this is allowed is a valid
        /// [`kopiur_api::consts::ALLOW_REINITIALIZE_ANNOTATION`] matching the
        /// pinned `status.uniqueId` — i.e. the human asked for a deliberate
        /// re-initialize of a wiped backend. Drives the "treat this one pass as
        /// a first bootstrap" behavior (strict, non-probe launch; fresh seed).
        via_reinit_ack: bool,
    },
    /// `spec.create.enabled` is false. `also_pinned` records that the once-Ready
    /// pin ALSO blocks, so the message can name both fixes at once instead of
    /// handing the user a two-step diagnosis (enable create, hit the pin, ack).
    DisabledBySpec {
        /// A `status.uniqueId` is pinned too, with no valid ack.
        also_pinned: bool,
    },
    /// The spec opted in, but this repository has been `Ready` before (a pinned
    /// `status.uniqueId`) and no valid ack is present. The load-bearing
    /// data-safety invariant: never silently create an empty repository over a
    /// wiped one.
    PinnedOnceReady,
}

/// The create decision a launch actually applies: whether `create` may be
/// attempted on THIS pass, and — when it may not — the reason to hand the mover.
///
/// The two travel together on purpose. Deriving them separately is what produced
/// the review's C1: `create_enabled` was read straight off [`CreateGate`], which
/// says nothing about the phase, so a `Ready` repository carrying a standing
/// valid ack shipped `auto_create: true` on its ordinary health probe. A probe is
/// still a real bootstrap in the mover (`probe_only` gates only the catalog
/// listing), so a wipe under that ack would have been silently re-created — and
/// because a probe never rebinds identity, `status.uniqueId` would keep naming
/// the destroyed repository, leaving the ack valid and the repository armed to do
/// it again forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveCreate {
    /// May this launch create a repository at the backend?
    pub allowed: bool,
    /// Why not, when `allowed` is false — carried to the mover as
    /// [`kopiur_mover::workspec::CreateBlock`] so its decline message is
    /// accurate. `None` exactly when `allowed` is true.
    pub block: Option<kopiur_mover::workspec::CreateBlock>,
    /// `allowed` holds ONLY because of a valid, armed `allow-reinitialize` ack
    /// (never on a first bootstrap). Carried to the mover as
    /// [`kopiur_mover::workspec::BootstrapRepositoryOp::create_via_reinit_ack`]
    /// and into [`kopiur_mover::bootstrap::CreateGrant::ReinitAck`], which
    /// narrows the create arm to a `NotFound` whose stderr proves the storage
    /// holds no repository — a plain `NotFound` (unbound mount, wrong prefix)
    /// under an ack declines instead of creating (review wave 2, finding 1b).
    /// `false` whenever `allowed` is false.
    pub via_reinit_ack: bool,
}

impl EffectiveCreate {
    /// The typed create permission the mover-side gate consumes. Total over the
    /// two booleans this struct carries, so a caller cannot hand the gate a
    /// `via_reinit_ack` create that was never allowed.
    pub fn grant(self) -> kopiur_mover::bootstrap::CreateGrant {
        kopiur_mover::bootstrap::CreateGrant::from_flags(self.allowed, self.via_reinit_ack)
    }
}

/// Resolve [`EffectiveCreate`] from the gate and the phase-gated
/// `reinit_requested` (`phase != Ready && Allowed { via_reinit_ack: true }`).
///
/// The ONE place the controller→mover mapping lives, so the work-spec builders
/// and the in-process bare-path connect arm can never disagree about either half
/// of the decision. Exhaustive over [`CreateGate`].
///
/// The load-bearing arm is `Allowed { via_reinit_ack: true }` with
/// `reinit_requested == false` — a healthy repository whose owner left the ack in
/// their GitOps manifest. That must behave exactly like `PinnedOnceReady`: no
/// create, and if the backend has just vanished, the re-initialize hint. The ack
/// only becomes a create permission once the repository has actually left
/// `Ready`, which under the default `onFailure: Degrade` is one probe failure
/// away and under `Alert` never happens at all — the Alert contract ("never
/// auto-recreates, whatever else is true") therefore survives a standing ack.
///
/// ```
/// use kopiur_controller::health::{create_gate, effective_create};
///
/// // First bootstrap, opted in: create.
/// let first = create_gate(true, None, None);
/// assert!(effective_create(first, false).allowed);
///
/// // Once-Ready (pinned uniqueId), no ack: NEVER create. The data-safety
/// // invariant, and it does not care what the phase says.
/// let pinned = create_gate(true, Some("abc123"), None);
/// assert!(!effective_create(pinned, false).allowed);
/// assert!(!effective_create(pinned, true).allowed);
///
/// // Not opted in: never create.
/// assert!(!effective_create(create_gate(false, None, None), false).allowed);
///
/// // Acked THIS pinned id — and the phase is what decides. Dormant while the
/// // repository is healthy; a permission only once it has left `Ready`.
/// let acked = create_gate(true, Some("abc123"), Some("abc123"));
/// assert!(!effective_create(acked, false).allowed); // Ready: a no-op
/// assert!(effective_create(acked, true).allowed);   // Failed/Degraded: re-initialize
/// ```
pub fn effective_create(gate: CreateGate, reinit_requested: bool) -> EffectiveCreate {
    use kopiur_mover::workspec::CreateBlock;
    let allow = |allowed: bool, block: Option<CreateBlock>| EffectiveCreate {
        allowed,
        block,
        via_reinit_ack: false,
    };
    match gate {
        CreateGate::Allowed {
            via_reinit_ack: false,
        } => allow(true, None),
        CreateGate::Allowed {
            via_reinit_ack: true,
        } => {
            if reinit_requested {
                EffectiveCreate {
                    allowed: true,
                    block: None,
                    via_reinit_ack: true,
                }
            } else {
                // Ready + a standing valid ack: dormant, not armed.
                allow(
                    false,
                    Some(CreateBlock::OnceReadyPinned {
                        also_spec_disabled: false,
                    }),
                )
            }
        }
        CreateGate::DisabledBySpec { also_pinned: false } => {
            allow(false, Some(CreateBlock::SpecDisabled))
        }
        // Both block: the mover names both fixes in one message rather than
        // sending the user round the loop twice.
        CreateGate::DisabledBySpec { also_pinned: true } => allow(
            false,
            Some(CreateBlock::OnceReadyPinned {
                also_spec_disabled: true,
            }),
        ),
        CreateGate::PinnedOnceReady => allow(
            false,
            Some(CreateBlock::OnceReadyPinned {
                also_spec_disabled: false,
            }),
        ),
    }
}

/// Decide [`CreateGate`] from the spec flag, the pinned `status.uniqueId`, and
/// the raw [`kopiur_api::consts::ALLOW_REINITIALIZE_ANNOTATION`] value.
///
/// An ack is VALID only when it equals the pinned id and both are non-empty; an
/// ack with no pin is inert (there is nothing to re-initialize), and an ack that
/// no longer matches the pin — the state the annotation lands in the instant a
/// successful re-init mints a new id — is inert too. That is what makes the ack
/// self-expiring and safe to leave in a GitOps manifest.
///
/// The pin is checked BEFORE the spec flag reports on its own: when both block,
/// the answer is `DisabledBySpec { also_pinned: true }`, never a bare
/// `DisabledBySpec`.
pub fn create_gate(
    spec_create_enabled: bool,
    unique_id: Option<&str>,
    reinit_ack: Option<&str>,
) -> CreateGate {
    let pinned = unique_id.filter(|id| !id.is_empty());
    let ack_valid = match (pinned, reinit_ack.filter(|a| !a.is_empty())) {
        (Some(id), Some(ack)) => id == ack,
        _ => false,
    };
    match (spec_create_enabled, pinned, ack_valid) {
        (false, pinned, _) => CreateGate::DisabledBySpec {
            also_pinned: pinned.is_some(),
        },
        (true, None, _) => CreateGate::Allowed {
            via_reinit_ack: false,
        },
        (true, Some(_), true) => CreateGate::Allowed {
            via_reinit_ack: true,
        },
        (true, Some(_), false) => CreateGate::PinnedOnceReady,
    }
}

/// The in-process bare-path twin of the mover's `bootstrap_declined` #435 arm:
/// turn a failed in-process connect into a
/// [`crate::io::BootstrapFailure::RepositoryReinitializeBlocked`], or `None` when
/// this failure is not that case and the caller should keep its ordinary
/// kopia-class handling.
///
/// The in-process connect path (a bare `backend.filesystem` repository, which
/// needs no mover Job) never reaches `bootstrap_declined`, so without this it
/// would report a bare `NotFound` — the #435 bug, one layer down.
///
/// `block` is [`EffectiveCreate::block`] — the phase-gated decision, not the raw
/// gate — so a `Ready` repository carrying a standing valid ack reports the
/// re-initialize hint here exactly as it does on the Job path.
///
/// Both guards matter:
/// * only [`kopiur_mover::workspec::CreateBlock::OnceReadyPinned`] qualifies —
///   a spec opt-out on a never-bootstrapped repository is the *other* sentinel,
///   and create being ALLOWED means there is no decline to explain;
/// * a `NotFound` counts only when kopia's stderr says the storage holds no
///   repository ([`kopiur_kopia::notfound_is_uninitialized`]) — the same test
///   the mover applies. A missing mount or a wrong `path` is also `NotFound`,
///   and reporting *that* as a vanished repository would hand the user an
///   annotate command that destroys nothing and fixes nothing.
///
/// The message comes from [`kopiur_mover::bootstrap::reinitialize_blocked_message`],
/// the single producer shared with the Job path — a byte of drift between the two
/// would turn every alternating reconcile into a real status write.
pub fn inprocess_reinitialize_block(
    block: Option<kopiur_mover::workspec::CreateBlock>,
    err: &kopiur_kopia::KopiaError,
    kind: &str,
    name: &str,
    namespace: Option<&str>,
    pinned_unique_id: Option<&str>,
) -> Option<crate::io::BootstrapFailure> {
    let also_spec_disabled = match block? {
        kopiur_mover::workspec::CreateBlock::OnceReadyPinned { also_spec_disabled } => {
            also_spec_disabled
        }
        kopiur_mover::workspec::CreateBlock::SpecDisabled => return None,
    };
    if err.class() != kopiur_kopia::KopiaErrorClass::NotFound
        || !err
            .stderr_tail()
            .is_some_and(kopiur_kopia::notfound_is_uninitialized)
    {
        return None;
    }
    Some(crate::io::BootstrapFailure::RepositoryReinitializeBlocked {
        message: kopiur_mover::bootstrap::reinitialize_blocked_message(
            kind,
            name,
            namespace,
            pinned_unique_id?,
            also_spec_disabled,
        ),
    })
}

/// Whether this pass should REPORT a mismatched `allow-reinitialize` ack
/// (the `InvalidReinitializeAck` Warning).
///
/// `reinit_ack_mismatched` alone is not the answer, and the difference is the
/// review's I2. The instant a successful re-initialize mints a new `uniqueId`,
/// the ack the user applied — and quite reasonably left in their GitOps
/// manifest — stops matching the pin. Reporting that on the now-`Ready`
/// repository turns the reward for doing exactly the right thing into a
/// permanent Warning, which contradicts the annotation's whole self-expiring,
/// safe-to-leave-in-Git contract.
///
/// So a stale ack on a `Ready` repository is inert AND silent. It becomes worth
/// reporting again only once the repository has left `Ready` — the only state in
/// which an ack could do anything, and the state in which a user is actually
/// looking.
pub fn report_reinit_ack_mismatch(
    phase_is_ready: bool,
    unique_id: Option<&str>,
    reinit_ack: Option<&str>,
) -> bool {
    !phase_is_ready && reinit_ack_mismatched(unique_id, reinit_ack)
}

/// Whether a `reinitialize` ack is PRESENT on the object but does not match the
/// pinned `status.uniqueId` — the fail-safe "ignored, and the user should be
/// told" case. `false` when there is no ack, no pin, or the ack is valid.
pub fn reinit_ack_mismatched(unique_id: Option<&str>, reinit_ack: Option<&str>) -> bool {
    match (
        unique_id.filter(|id| !id.is_empty()),
        reinit_ack.filter(|a| !a.is_empty()),
    ) {
        (Some(id), Some(ack)) => id != ack,
        _ => false,
    }
}

/// Whether a VALID `allow-reinitialize` ack may act on THIS pass, judged from the
/// repository's current parked verdict (review wave 2, finding 1a).
///
/// A valid ack plus `phase != Ready` used to be the whole test, and that is one
/// lock too few. The annotation is documented as safe to leave in a GitOps
/// manifest, so it routinely outlives the wipe it acknowledged — and "not
/// `Ready`" is true of EVERY excursion: a credential rotation gone wrong, a
/// transient outage, an unbound NFS mount, a recreated-but-empty bucket. With
/// the mover's `auto_create` taking the `Create` arm on any `NotFound`, an ack
/// left in Git would silently re-initialize and re-pin over any of those. So the
/// ack is a permission ONLY while kopiur has already OBSERVED "backend reachable,
/// repository absent" for the pinned id, which is exactly one of two verdicts:
///
/// * the terminal park — `Ready`/`Bootstrapped` reason
///   [`crate::consts::REPOSITORY_REINITIALIZE_BLOCKED_REASON`];
/// * the breaker's — `BackendReachable` reason [`REPOSITORY_VANISHED_REASON`],
///   the `Degraded` step under `onFailure: Degrade` before the park.
///
/// Anything else (an unreachable backend, a wrong password, a deadline, or no
/// verdict at all) leaves the ack DORMANT and names the verdict that keeps it so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReinitAckArming {
    /// kopiur has observed the wiped-repository verdict for this pin: a valid
    /// ack re-initializes on the next pass off `Ready`.
    Armed,
    /// The current verdict is not that one. `reason` is what the `Ready`
    /// condition says (or `"none"` when it says nothing yet), for the Warning
    /// that tells the user why their annotation did nothing.
    Dormant {
        /// The `Ready` condition's reason, or `"none"`.
        reason: String,
    },
}

/// Classify the repository's current conditions for the re-initialize ack. Pure.
pub fn reinit_ack_arming(conditions: &[Condition]) -> ReinitAckArming {
    let reason_of = |type_: &str| {
        conditions
            .iter()
            .find(|c| c.type_ == type_)
            .map(|c| c.reason.as_str())
    };
    let blocked = |type_: &str| {
        reason_of(type_) == Some(crate::consts::REPOSITORY_REINITIALIZE_BLOCKED_REASON)
    };
    if blocked(crate::consts::READY_CONDITION)
        || blocked(REPOSITORY_BOOTSTRAPPED_CONDITION)
        || reason_of(BACKEND_REACHABLE_CONDITION) == Some(REPOSITORY_VANISHED_REASON)
    {
        return ReinitAckArming::Armed;
    }
    ReinitAckArming::Dormant {
        reason: reason_of(crate::consts::READY_CONDITION)
            .filter(|r| !r.is_empty())
            .unwrap_or("none")
            .to_string(),
    }
}

/// "The human asked for a deliberate re-initialize, this repository is not
/// currently healthy, AND kopiur has already seen the backend empty for this
/// pin." The single predicate every gate site computes `reinit_requested` from,
/// so the two locks — phase and verdict — can never be applied at one site and
/// forgotten at another. Pure.
///
/// `ack_valid` is `valid_reinit_ack(..).is_some()` — the ack equals the pinned
/// `status.uniqueId`. The `!phase_is_ready` half is the review's C1 (a standing
/// ack on a healthy repository must never arm a probe); the arming half is wave
/// 2's finding 1a.
pub fn reinit_requested(phase_is_ready: bool, ack_valid: bool, arming: &ReinitAckArming) -> bool {
    !phase_is_ready
        && ack_valid
        && match arming {
            ReinitAckArming::Armed => true,
            ReinitAckArming::Dormant { .. } => false,
        }
}

/// Whether this pass should REPORT a valid-but-dormant ack (the
/// `ReinitializeAckDormant` Warning): the ack matches the pin, the repository is
/// off `Ready`, and the verdict is not the wiped-repository one. Returns the
/// verdict reason to name. Pure.
pub fn report_reinit_ack_dormant(
    phase_is_ready: bool,
    unique_id: Option<&str>,
    reinit_ack: Option<&str>,
    arming: &ReinitAckArming,
) -> Option<String> {
    let ack_valid = match (
        unique_id.filter(|id| !id.is_empty()),
        reinit_ack.filter(|a| !a.is_empty()),
    ) {
        (Some(id), Some(ack)) => id == ack,
        _ => false,
    };
    if phase_is_ready || !ack_valid {
        return None;
    }
    match arming {
        ReinitAckArming::Armed => None,
        ReinitAckArming::Dormant { reason } => Some(reason.clone()),
    }
}

/// Whether a backend health probe is due now: the probe is enabled, the
/// repository was previously bootstrapped (`uniqueId` set — a probe of a
/// never-bootstrapped repo is meaningless), and `last_probe_at + interval <= now`
/// (or it has never probed). Keyed on `bootstrapped_before`, NOT on `phase ==
/// Ready`, so the probe keeps firing even after it has raised an alert.
///
/// Reuses [`crate::catalog::refresh_due`] for the timer so the probe and the
/// catalog re-scan share identical, deterministic due-logic.
pub fn health_probe_due(
    bootstrapped_before: bool,
    enabled: bool,
    last_probe_at: Option<&str>,
    interval: std::time::Duration,
    now: DateTime<Utc>,
) -> bool {
    enabled && bootstrapped_before && crate::catalog::refresh_due(last_probe_at, interval, now)
}

/// Extra headroom over the bootstrap Job's own deadline before a stamped
/// `probeAttemptAt` is treated as abandoned. Covers the gap between the Job going
/// terminal and the controller finalizing it (a restart, a requeue backoff).
pub const PROBE_ATTEMPT_GRACE_SECS: i64 = 60;

/// The bootstrap Job's `activeDeadlineSeconds`: the user's override, else
/// [`crate::consts::BOOTSTRAP_JOB_DEADLINE_SECS`]. One definition shared by the Job
/// builder and [`probe_attempt_timeout`], so the launch bound and the gate that
/// waits on it can never disagree.
pub fn bootstrap_deadline_seconds(active_deadline_seconds: Option<i64>) -> i64 {
    active_deadline_seconds.unwrap_or(crate::consts::BOOTSTRAP_JOB_DEADLINE_SECS)
}

/// How long a stamped `probeAttemptAt` still means "a probe Job is in flight".
///
/// Derived from the Job's own deadline rather than the probe interval: the
/// interval floor is 30s (and the e2e uses exactly that), so a slow backend would
/// be declared abandoned mid-flight. A bootstrap Job cannot outlive its
/// `activeDeadlineSeconds`, so that plus a grace window is the true upper bound.
pub fn probe_attempt_timeout(active_deadline_seconds: i64) -> std::time::Duration {
    std::time::Duration::from_secs(
        active_deadline_seconds
            .saturating_add(PROBE_ATTEMPT_GRACE_SECS)
            .max(1) as u64,
    )
}

/// Whether a probe Job launched at `attempt_at` is still plausibly in flight.
///
/// **Fails OPEN**: an absent or unparseable stamp reads as "not pending", so a
/// malformed value can never wedge the probe forever. This controller is the only
/// writer of the field, mirroring [`crate::catalog::scan_requested_due`]'s
/// reasoning.
pub fn probe_attempt_pending(
    attempt_at: Option<&str>,
    timeout: std::time::Duration,
    now: DateTime<Utc>,
) -> bool {
    let Some(raw) = attempt_at else {
        return false;
    };
    let Ok(started) = DateTime::parse_from_rfc3339(raw) else {
        return false;
    };
    let Ok(timeout) = chrono::Duration::from_std(timeout) else {
        return false;
    };
    started.with_timezone(&Utc) + timeout > now
}

/// What the backend health probe wants from this reconcile pass.
///
/// A closed enum so both reconcilers stay symmetric and a new variant cannot
/// compile until every arm accounts for it (CLAUDE.md "type-safety end-to-end").
/// It replaces the bare `probe_due` bool, whose single value had to serve two
/// incompatible questions — "should I launch a probe?" and "is this finished Job
/// my probe's result?" — which is precisely how #273 happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeAction {
    /// Nothing to do: disabled, never bootstrapped, not `Ready`, or not yet due.
    Idle,
    /// A probe is due and none is in flight — (re)launch the bootstrap Job.
    Launch,
    /// A probe Job was launched and its result has not been finalized yet. The
    /// finished Job MUST be allowed through to `finalize_*` — recycling it here is
    /// the #273 livelock.
    AwaitingResult,
}

impl ProbeAction {
    /// Whether this pass should launch (or recycle-then-relaunch) a probe Job.
    pub fn launches(self) -> bool {
        match self {
            Self::Launch => true,
            Self::Idle | Self::AwaitingResult => false,
        }
    }

    /// Whether a finished bootstrap Job observed on this pass is *this probe's*
    /// result, and must therefore be finalized as a probe rather than recycled.
    pub fn awaits_result(self) -> bool {
        match self {
            Self::AwaitingResult => true,
            Self::Idle | Self::Launch => false,
        }
    }
}

/// Decide what the probe wants from this pass.
///
/// **The #273 fix, and the mirror image of [`crate::catalog::scan_requested_pending`].**
/// That doc comment warns against using the *rate-limited launch* predicate at
/// *finalize* time. This is the converse hazard: `lastProbeAt` is a *finalize-side*
/// stamp, and gating the *launch-side* recycle on it alone means the gate deletes
/// every Job whose completion would have cleared it — so `finalize_*` (the only
/// writer of `lastProbeAt`) is unreachable and the probe recycles its Job forever.
/// The launch-side stamp `probeAttemptAt` is what breaks that cycle.
///
/// `phase_is_ready` is load-bearing twice over. It stops a probe from racing a real
/// (re-)bootstrap — mirroring [`crate::catalog::bootstrap_recycle_due`]'s own
/// `if !phase_is_ready { return false }` guard, which the probe arm was missing —
/// and it stops a terminally-`Failed` repository's lingering Job from being re-read
/// as a probe, which would flip it back to `Ready` (see `finalize_probe_failure`).
/// It does NOT weaken [`health_probe_due`]'s deliberate "keyed on
/// `bootstrapped_before`, not `phase == Ready`" property: a repository that has
/// raised an alert *stays* `Ready` by design, so it keeps probing.
#[allow(clippy::too_many_arguments)]
pub fn probe_action(
    phase_is_ready: bool,
    bootstrapped_before: bool,
    enabled: bool,
    last_probe_at: Option<&str>,
    probe_attempt_at: Option<&str>,
    interval: std::time::Duration,
    attempt_timeout: std::time::Duration,
    now: DateTime<Utc>,
) -> ProbeAction {
    if !(enabled && bootstrapped_before && phase_is_ready) {
        return ProbeAction::Idle;
    }
    if probe_attempt_pending(probe_attempt_at, attempt_timeout, now) {
        return ProbeAction::AwaitingResult;
    }
    if health_probe_due(bootstrapped_before, enabled, last_probe_at, interval, now) {
        return ProbeAction::Launch;
    }
    ProbeAction::Idle
}

/// How a failing probe is classified — the load-bearing distinction the user
/// demanded before anything destructive is ever even *suggested*.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeFailureKind {
    /// Backend reachable, kopia format blob absent (`RepositoryNotInitialized`) —
    /// a candidate *vanished* repository. Still only an alert.
    Vanished,
    /// Backend unreachable, mount/path missing, or auth/lock failed — NOT a
    /// confirmed wipe. kopiur never treats it as one.
    Unreachable,
    /// The probe/bootstrap Job was killed by its `activeDeadlineSeconds` before
    /// kopia could report a verdict (issue #414): the backend may be reachable
    /// but SLOW — a cold-cache `kopia repository connect` scales with
    /// index-blob count. Counts toward the breaker threshold (a repository
    /// that cannot be confirmed healthy pauses backups/replication), but
    /// maintenance keeps running: index compaction is the cure
    /// (`maintenance_may_proceed`), and the retry deadline escalates.
    TimedOut,
}

impl ProbeFailureKind {
    /// The stable metric-label value (`vanished` / `unreachable` /
    /// `timed_out`), shared by the `kopiur_repository_health_probe_failures`
    /// `outcome` label and the `kopiur_repository_breaker_trips` `probe_kind`
    /// label so dashboards join the two on identical values.
    pub fn label(self) -> &'static str {
        match self {
            ProbeFailureKind::Vanished => "vanished",
            ProbeFailureKind::Unreachable => "unreachable",
            ProbeFailureKind::TimedOut => "timed_out",
        }
    }
}

/// Classify a [`crate::io::BootstrapFailure`] as the unified backend sensor's
/// failure kind — the ONE place the mapping lives (it was four hand-copied
/// two-way collapses across the twins before #414). Exhaustive: only the two
/// genuine "the backend answered and holds no repository" sentinels
/// (`RepositoryNotInitialized` and its #435 sibling
/// `RepositoryReinitializeBlocked`) may read as *vanished*
/// (a wrong "absent" here could, in a future auto-recreate, be catastrophic),
/// only a Job-deadline kill reads as *timed out*, and everything else is the
/// conservative *unreachable*.
pub fn probe_failure_kind(failure: &crate::io::BootstrapFailure) -> ProbeFailureKind {
    use crate::io::BootstrapFailure;
    match failure {
        BootstrapFailure::RepositoryNotInitialized => ProbeFailureKind::Vanished,
        // #435: the same observation (an answering backend with no repository),
        // only with a different reason for declining to create one. The probe's
        // `RepositoryVanished` copy is exactly right for it.
        BootstrapFailure::RepositoryReinitializeBlocked { .. } => ProbeFailureKind::Vanished,
        BootstrapFailure::JobDeadlineExceeded { .. } => ProbeFailureKind::TimedOut,
        BootstrapFailure::Backend { .. }
        | BootstrapFailure::JobFailedWithoutResult { .. }
        | BootstrapFailure::Seed { .. }
        | BootstrapFailure::SeedMoverTooOld
        | BootstrapFailure::InternalInconsistency { .. } => ProbeFailureKind::Unreachable,
    }
}

/// A Warning event produced by the probe (machine `reason`, remediation `action`,
/// human `message`).
pub struct ProbeWarning {
    /// Machine-readable reason (e.g. `RepositoryVanished`).
    pub reason: &'static str,
    /// Remediation hint carried as the event `action`.
    pub action: &'static str,
    /// Human-readable message for `kubectl describe`.
    pub message: String,
}

/// The result of folding a probe outcome into a repository's health state: the
/// updated `conditions` array (always — to fold into the next status patch), the
/// new `health` status sub-object to pin, and (only on a transition) the Warning
/// event to publish.
pub struct ProbeUpdate {
    /// Conditions with `BackendReachable` upserted in place (order-stable).
    pub conditions: Vec<Condition>,
    /// The `status.health` sub-object to write (counters + timestamps).
    pub health: RepositoryHealthStatus,
    /// `Some` only when the alert state *transitions* (first crossing of the
    /// failure threshold, or a change of failure reason) — fired once per episode.
    pub event: Option<ProbeWarning>,
}

/// Fold a **successful** probe into the health state: `BackendReachable=True`,
/// stamp `lastProbeAt`/`lastHealthyAt`, and reset the failure debounce. Phase is
/// the caller's concern and stays `Ready`.
pub fn reconcile_probe_success(
    existing: &[Condition],
    now: &str,
    generation: Option<i64>,
) -> ProbeUpdate {
    let conditions = io::upsert_condition(
        existing,
        BACKEND_REACHABLE_CONDITION,
        true,
        BACKEND_REACHABLE_REASON,
        "the last health probe reached the backend and the repository is present",
        generation,
    );
    ProbeUpdate {
        conditions,
        health: RepositoryHealthStatus {
            last_probe_at: Some(now.to_string()),
            last_healthy_at: Some(now.to_string()),
            consecutive_probe_failures: None,
            first_failure_at: None,
            probe_attempt_at: None,
        },
        event: None,
    }
}

/// The `status.health` merge-patch fragment for a **successful** probe. Emits
/// explicit JSON `null` for the two failure-debounce fields so an RFC 7386 merge
/// patch actually CLEARS them: a `None` would be `skip_serializing_if`-elided and
/// leave the prior failing streak in the stored object, which re-fires the loud
/// alert on the very next single failure (defeating `failureThreshold`). Use this
/// instead of serializing [`reconcile_probe_success`]'s `health` directly.
pub fn probe_success_health_patch(now: &str) -> serde_json::Value {
    serde_json::json!({
        "lastProbeAt": now,
        "lastHealthyAt": now,
        "consecutiveProbeFailures": serde_json::Value::Null,
        "firstFailureAt": serde_json::Value::Null,
        // Retire the launch-side attempt stamp: this probe's result is now recorded,
        // so the next pass must read `Idle`/`Launch`, never `AwaitingResult` (#273).
        "probeAttemptAt": serde_json::Value::Null,
    })
}

/// The `status.health` merge-patch fragment for a **failing** probe.
///
/// [`reconcile_probe_failure`] returns a typed [`RepositoryHealthStatus`], and every
/// field is `skip_serializing_if = "Option::is_none"` — so serializing it directly
/// can never CLEAR `probeAttemptAt`; the `None` is simply elided and the stale stamp
/// survives in the stored object, leaving the repository stuck `AwaitingResult` until
/// the timeout and making the *next* finished Job read as a probe. Emits the explicit
/// RFC 7386 null the merge needs. Success twin: [`probe_success_health_patch`].
pub fn probe_failure_health_patch(health: &RepositoryHealthStatus) -> serde_json::Value {
    let mut value = serde_json::to_value(health).unwrap_or_else(|_| serde_json::json!({}));
    value["probeAttemptAt"] = serde_json::Value::Null;
    value
}

/// The `status.health` merge-patch fragment written when a bootstrap Job is
/// **launched**: stamps `probeAttemptAt` for a probe-style launch, or explicitly
/// clears it for any other launch.
///
/// Clearing is not optional. A strict relaunch (spec change, reverify) that merely
/// *left* a stale stamp alone would have its result re-read as a probe on the next
/// pass — fabricating `lastHealthyAt` from a connect no probe requested, and (worse)
/// routing a genuine bootstrap failure into `finalize_probe_failure`, which under
/// `onFailure: Alert` (or below the threshold) writes `phase: Ready`. Writing
/// `now | null` at the single launch site kills that whole class at the source.
pub fn probe_attempt_health_patch(launched_at: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "probeAttemptAt": match launched_at {
            Some(now) => serde_json::Value::String(now.to_string()),
            None => serde_json::Value::Null,
        },
    })
}

/// Whether the repository's `BackendReachable` condition is currently `True`.
/// An absent condition reads as *not* True — the unified success fold then
/// writes it once (converging to True), so absence never persists past one
/// successful finalize.
pub fn backend_reachable_true(conditions: &[Condition]) -> bool {
    conditions
        .iter()
        .find(|c| c.type_ == BACKEND_REACHABLE_CONDITION)
        .is_some_and(|c| c.status == "True")
}

/// Why [`success_fold`] decided a successful bootstrap finalize must write
/// probe-health state. A closed enum so tests (and log lines) can name the
/// exact trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuccessFoldReason {
    /// This finalize is a probe run's own result. Always written — a probe
    /// consumes (deletes) its Job exactly once, so this can never re-run on the
    /// same result.
    Probe,
    /// First successful strict finalize with no `lastProbeAt` on record: seed
    /// the stamp so `health_probe_due` (which fires when `lastProbeAt` is
    /// `None`) does not launch a redundant probe Job fleet-wide right after the
    /// default-on upgrade — the strict connect that just succeeded IS a fresh
    /// backend verdict.
    Seed,
    /// A failure streak is recorded (or the `BackendReachable` condition is not
    /// `True`): any successful strict connect is proof the backend is healthy
    /// again, so heal the stale state. This is what closes the breaker after a
    /// `Degraded` repository re-connects (M4).
    Heal,
}

/// The pieces a successful finalize folds into its status patch when
/// [`success_fold`] says a write is warranted.
pub struct SuccessFold {
    /// Why the write is happening (probe result / seeding / healing).
    pub reason: SuccessFoldReason,
    /// The `status.health` merge-patch fragment — [`probe_success_health_patch`],
    /// which stamps `lastProbeAt`/`lastHealthyAt` and emits the explicit RFC 7386
    /// nulls that clear the failure debounce and retire `probeAttemptAt`.
    pub health_patch: serde_json::Value,
}

/// Decide whether a **successful** bootstrap finalize (probe or strict) should
/// fold probe-success health state into its status patch — and refuse when it
/// would change nothing.
///
/// **The refusal is the load-bearing part.** The strict-bootstrap success arm
/// re-runs on EVERY reconcile while the finished bootstrap Job lingers (~1h
/// TTL), and its status write is guarded by `patch_status_if_changed`: the
/// steady-state pass must be a byte-stable no-op or the write bumps
/// `resourceVersion`, re-triggers the reconciler through its own primary
/// watch, and hot-loops. A naive "stamp `lastProbeAt: now` on every success"
/// would differ on every pass. So the fold fires only when:
///
/// * `probe_run` — a probe's own result; safe to stamp unconditionally because
///   the probe deletes its Job after finalizing (once-only), or
/// * `lastProbeAt` was never stamped — one-time seeding (see
///   [`SuccessFoldReason::Seed`]), or
/// * a failure streak / non-`True` `BackendReachable` needs healing (see
///   [`SuccessFoldReason::Heal`]).
///
/// In the steady state (strict re-read, seeded, healthy) it returns `None` and
/// the fold contributes NOTHING to the patch.
pub fn success_fold(
    probe_run: bool,
    health: Option<&RepositoryHealthStatus>,
    backend_reachable_true: bool,
    now: &str,
) -> Option<SuccessFold> {
    let reason = if probe_run {
        SuccessFoldReason::Probe
    } else if health.and_then(|h| h.last_probe_at.as_deref()).is_none() {
        SuccessFoldReason::Seed
    } else if health
        .and_then(|h| h.consecutive_probe_failures)
        .unwrap_or(0)
        > 0
        || health.and_then(|h| h.first_failure_at.as_deref()).is_some()
        || !backend_reachable_true
    {
        SuccessFoldReason::Heal
    } else {
        // Steady state: healthy, seeded, not a probe. Writing anything here
        // (even an identical value with a fresh timestamp) defeats the
        // byte-stable no-op the finalize arm depends on.
        return None;
    };
    Some(SuccessFold {
        reason,
        health_patch: probe_success_health_patch(now),
    })
}

/// Fold ONE backend failure into the unified sensor's `status.health` state:
/// streak = prior+1, `firstFailureAt` continues an active streak (fresh stamp
/// on a new episode), `lastProbeAt` = now — the anchor
/// [`strict_retry_holdoff`] measures the relaunch backoff from. Extracted from
/// [`reconcile_probe_failure`] (which delegates) so the result-less recycle
/// route can arm the SAME holdoff (#415: that route previously wrote no
/// health at all, so the anchor went stale and the gate failed open into a
/// flat ~2.5-minute relaunch metronome).
///
/// Widening note: this stamps `lastProbeAt` on repositories no probe ever ran
/// against. That is safe for `health_probe_due`'s timer because `probe_action`
/// requires `phase_is_ready` and every writer here also writes a non-Ready
/// phase; and it is exactly what the holdoff needs (a per-failure anchor).
/// `probe_attempt_at` is `None` here — callers MUST patch through
/// [`probe_failure_health_patch`], which emits the explicit JSON null a typed
/// `None` cannot express through a merge patch.
pub fn failure_streak_health(
    prior: Option<&RepositoryHealthStatus>,
    now: &str,
) -> RepositoryHealthStatus {
    let prior_failures = prior
        .and_then(|h| h.consecutive_probe_failures)
        .unwrap_or(0)
        .max(0);
    let first_failure_at = prior
        .and_then(|h| {
            if prior_failures > 0 {
                h.first_failure_at.clone()
            } else {
                None
            }
        })
        .unwrap_or_else(|| now.to_string());
    RepositoryHealthStatus {
        last_probe_at: Some(now.to_string()),
        last_healthy_at: prior.and_then(|h| h.last_healthy_at.clone()),
        consecutive_probe_failures: Some(prior_failures + 1),
        first_failure_at: Some(first_failure_at),
        probe_attempt_at: None,
    }
}

/// Fold a **failing** probe into the health state (via
/// [`failure_streak_health`]), applying the consecutive-failure debounce: the
/// loud `BackendReachable=False` condition (and its Warning event) is raised
/// only once `failure_threshold` consecutive failures have accrued, so a
/// single transient blip never alarms or nudges a destructive manual recreate.
///
/// **Phase is the caller's concern** and is mode-dependent since M4: the caller
/// feeds the post-fold streak into [`breaker_verdict`] — under `onFailure:
/// Alert` (or below the threshold) the phase stays `Ready` (alert-only, the
/// pre-#345 contract); under the default `Degrade` a threshold-crossing streak
/// opens the circuit breaker and the caller moves the phase to `Degraded`.
/// This fn also feeds the STRICT retry loop while the breaker is open (the
/// recycle-to-`Degraded` path in both `finalize_bootstrap` twins folds it), so
/// `consecutiveProbeFailures` keeps climbing across probe *and* strict connect
/// failures — one unified backend sensor.
///
/// The event fires on a *transition*: the first reconcile that crosses the
/// threshold, or one where the failure *reason* changes (e.g. `BackendUnreachable`
/// → `RepositoryVanished`), so an escalation is never silently swallowed.
pub fn reconcile_probe_failure(
    existing: &[Condition],
    prior: Option<&RepositoryHealthStatus>,
    kind: ProbeFailureKind,
    failure_threshold: i64,
    now: &str,
    generation: Option<i64>,
) -> ProbeUpdate {
    let health = failure_streak_health(prior, now);
    let consecutive = health.consecutive_probe_failures.unwrap_or(1);

    let threshold = failure_threshold.max(1);
    if consecutive < threshold {
        // Debounce window: not yet confident. Leave conditions untouched (the prior
        // BackendReachable state stands) and emit no event.
        return ProbeUpdate {
            conditions: existing.to_vec(),
            health,
            event: None,
        };
    }

    let (reason, action, message): (&'static str, &'static str, String) = match kind {
        ProbeFailureKind::Vanished => (
            REPOSITORY_VANISHED_REASON,
            VERIFY_BACKEND_ACTION,
            format!(
                "kopia repository is missing: the backend is reachable but the format blob is \
                 gone ({consecutive} consecutive failing probes). Data blobs may still remain, \
                 so kopiur will not re-create it. Fix: before re-creating it, confirm the \
                 backend is empty and no other Repository/ClusterRepository uses it."
            ),
        ),
        ProbeFailureKind::Unreachable => (
            BACKEND_UNREACHABLE_REASON,
            CHECK_BACKEND_ACTION,
            format!(
                "repository backend failed its health probe ({consecutive} consecutive failing \
                 probes): it is unreachable, a path or mount is missing, or credentials or the \
                 lock failed. This is not treated as a wipe. Fix: check the backend, \
                 credentials, and any mounted volume."
            ),
        ),
        ProbeFailureKind::TimedOut => (
            PROBE_DEADLINE_EXCEEDED_REASON,
            RAISE_BOOTSTRAP_DEADLINE_ACTION,
            format!(
                "backend health probe hit its activeDeadlineSeconds ({consecutive} consecutive \
                 deadline-killed probes). The backend may be reachable but slow (e.g. a cold \
                 cache over a large index); this is not an outage. Fix: raise \
                 spec.bootstrap.failurePolicy.activeDeadlineSeconds; maintenance keeps running \
                 and shortens connect time."
            ),
        ),
    };

    // Fire on a transition: prior was not already `False` with this same reason.
    let prior_false_reason = existing
        .iter()
        .find(|c| c.type_ == BACKEND_REACHABLE_CONDITION)
        .filter(|c| c.status == "False")
        .map(|c| c.reason.as_str());
    let event = (prior_false_reason != Some(reason)).then_some(ProbeWarning {
        reason,
        action,
        message: message.clone(),
    });
    let conditions = io::upsert_condition(
        existing,
        BACKEND_REACHABLE_CONDITION,
        false,
        reason,
        &message,
        generation,
    );
    ProbeUpdate {
        conditions,
        health,
        event,
    }
}

// ---------------------------------------------------------------------------
// The repository circuit breaker (#345 M4).
//
// The probe (and the strict retry loop) is the sensor; `breaker_verdict` is the
// switch. Open = phase `Degraded`, which the backup/replication consumer gates
// read as "paused". Maintenance is deliberately EXEMPT since #413
// (`maintenance_may_proceed`): it keeps running unless the backend is
// confirmed unreachable/vanished, because index compaction is often the cure.
// Closed again by any successful strict connect via `success_fold`'s Heal case.
// ---------------------------------------------------------------------------

/// What a threshold-crossing check decides for the repository phase. A closed
/// two-state enum so both reconcilers `match` exhaustively (CLAUDE.md
/// "type-safety end-to-end") and a future variant cannot compile unhandled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerVerdict {
    /// Keep the phase `Ready`: the streak is below the threshold, or the spec
    /// chose `onFailure: Alert` (alert-only, the pre-#345 contract).
    StayReady,
    /// Open the circuit breaker: move the phase to `Degraded`, pausing backups,
    /// maintenance, and replication until a connect succeeds (recovery is
    /// automatic via the strict retry loop + `success_fold`).
    Open,
}

/// Decide whether a failing backend sensor opens the circuit breaker: `Open`
/// iff `consecutive >= threshold` (clamped to at least 1, mirroring
/// [`reconcile_probe_failure`]) AND the effective policy is
/// [`ProbeOnFailure::Degrade`]. Exhaustive over [`ProbeOnFailure`].
///
/// Deliberately does NOT take a [`ProbeFailureKind`]: BOTH kinds open the
/// breaker. `Unreachable` is the obvious outage; a `Vanished` verdict (backend
/// reachable, kopia format blob absent) ALSO makes every backup doomed, so
/// pausing is equally right — and the breaker's own strict re-check escalates a
/// *real* wipe to terminal `Failed` anyway: while `Degraded`, the strict retry
/// bootstrap runs with auto-create forbidden (pinned `uniqueId`, see
/// [`effective_create`]), so a truly absent repository comes back as the
/// `RepositoryNotInitialized` verdict, which
/// [`BootstrapFailure::retryable_outage_for_bootstrapped`](crate::io::BootstrapFailure::retryable_outage_for_bootstrapped)
/// refuses to recycle — parking the repository visibly at `Failed` instead of
/// looping `Degraded` forever over a backend that needs a human.
pub fn breaker_verdict(
    consecutive: i64,
    threshold: i64,
    on_failure: ProbeOnFailure,
) -> BreakerVerdict {
    match on_failure {
        ProbeOnFailure::Alert => BreakerVerdict::StayReady,
        ProbeOnFailure::Degrade => {
            if consecutive >= threshold.max(1) {
                BreakerVerdict::Open
            } else {
                BreakerVerdict::StayReady
            }
        }
    }
}

/// The machine `reason` carried by the kstatus `Ready` condition (and the
/// breaker-trip Warning event) while the breaker is open — reuses the
/// `BackendReachable` reason vocabulary so status and event agree on the cause.
pub fn breaker_reason(kind: ProbeFailureKind) -> &'static str {
    match kind {
        ProbeFailureKind::Vanished => REPOSITORY_VANISHED_REASON,
        ProbeFailureKind::Unreachable => BACKEND_UNREACHABLE_REASON,
        ProbeFailureKind::TimedOut => PROBE_DEADLINE_EXCEEDED_REASON,
    }
}

/// The remediation `action` for the breaker-trip Warning event, matching the
/// probe alert's own kind→action mapping.
pub fn breaker_action(kind: ProbeFailureKind) -> &'static str {
    match kind {
        ProbeFailureKind::Vanished => VERIFY_BACKEND_ACTION,
        ProbeFailureKind::Unreachable => CHECK_BACKEND_ACTION,
        ProbeFailureKind::TimedOut => RAISE_BOOTSTRAP_DEADLINE_ACTION,
    }
}

/// The BYTE-STABLE condition message written while the breaker is open: names
/// what is paused and that recovery is automatic, with no volatile detail (the
/// stderr tail rides the Warning event only), so the guarded status write is a
/// true no-op across repeated identical failures.
pub fn breaker_open_message(kind: ProbeFailureKind) -> &'static str {
    match kind {
        ProbeFailureKind::Vanished => {
            "the backend is reachable but the kopia repository is missing. Backups, maintenance, \
             and replication are paused until a connect succeeds; retrying with backoff \
             (kopiur never auto-recreates)"
        }
        ProbeFailureKind::Unreachable => {
            "the repository backend is unreachable. Backups, maintenance, and replication are \
             paused until a connect succeeds; retrying with backoff"
        }
        ProbeFailureKind::TimedOut => {
            "the repository connect keeps exceeding its bootstrap deadline. Backups and \
             replication are paused until a connect succeeds; maintenance still runs; retrying \
             with backoff and a longer deadline. Fix: if the backend is just slow, raise \
             spec.bootstrap.failurePolicy.activeDeadlineSeconds"
        }
    }
}

/// Everything a probe-failure finalize writes that depends on the breaker
/// verdict — computed purely (and unit-tested once for both repository kinds)
/// so the finalize IO fns stay thin callers, the house pattern.
pub struct ProbeFailurePhase {
    /// Whether this verdict OPENS the breaker: drives the trip event/metric
    /// (fired on the transition only) and the short requeue into the strict
    /// retry loop.
    pub opened: bool,
    /// The typed phase, for [`crate::io::ready_outcome_for_phase`].
    pub phase: RepositoryPhase,
    /// The phase as written into the status merge patch.
    pub phase_str: &'static str,
    /// The kstatus `Ready` condition reason.
    pub ready_reason: &'static str,
    /// The kstatus `Ready` condition message — byte-stable (volatile detail
    /// rides the Event only), so the guarded status write stays a no-op across
    /// repeated identical failures.
    pub ready_message: &'static str,
    /// The requeue after finalizing: the caller's steady probe cadence while
    /// the phase stays `Ready`, or a short hop into the strict retry loop
    /// (whose cadence [`strict_retry_holdoff`] then governs) once opened.
    pub requeue: std::time::Duration,
}

/// Map a [`BreakerVerdict`] + [`ProbeFailureKind`] to the phase/conditions/
/// requeue a probe-failure finalize writes. `StayReady` keeps writing
/// `phase: Ready` explicitly — so under `onFailure: Alert` (or below the
/// threshold) a stray `Initializing`/`Degraded` from an earlier path still
/// self-heals, the pre-#345 contract. `Open` writes `Degraded` with the
/// byte-stable breaker message; it must NOT self-heal back — only a successful
/// connect closes the breaker (via [`success_fold`]).
pub fn probe_failure_phase(
    verdict: BreakerVerdict,
    kind: ProbeFailureKind,
    steady_requeue: std::time::Duration,
) -> ProbeFailurePhase {
    match verdict {
        BreakerVerdict::StayReady => ProbeFailurePhase {
            opened: false,
            phase: RepositoryPhase::Ready,
            phase_str: "Ready",
            ready_reason: "Bootstrapped",
            ready_message: "repository connected; a health probe is failing (see \
                            BackendReachable), backups continue",
            requeue: steady_requeue,
        },
        BreakerVerdict::Open => ProbeFailurePhase {
            opened: true,
            phase: RepositoryPhase::Degraded,
            phase_str: "Degraded",
            ready_reason: breaker_reason(kind),
            ready_message: breaker_open_message(kind),
            requeue: std::time::Duration::from_secs(5),
        },
    }
}

/// The `status.phase` a bootstrap-Job LAUNCH (or a running-Job poll) writes for
/// a repository that is not yet `Ready`.
///
/// A `Degraded` repository keeps `Degraded` while its strict retry Job runs:
/// the breaker retries on a cycle, and flapping `Degraded`↔`Initializing` every
/// cycle would break any phase-keyed alert or gauge (audit 3d) — and briefly
/// misreport a paused repository as making first-bootstrap progress. Every
/// other pre-`Ready` state (first bootstrap, a spec-change re-bootstrap of a
/// `Ready`/`Failed` repo, a never-reconciled `Pending`) shows `Initializing` as
/// before. Exhaustive over [`RepositoryPhase`] — no `_ =>` — so a new phase
/// must choose.
pub fn launch_phase(prior: Option<&RepositoryPhase>) -> &'static str {
    match prior {
        Some(RepositoryPhase::Degraded) => "Degraded",
        Some(
            RepositoryPhase::Pending
            | RepositoryPhase::Initializing
            | RepositoryPhase::Ready
            | RepositoryPhase::Failed,
        )
        | None => "Initializing",
        // A phase this build cannot interpret is not a known-paused `Degraded`
        // repository, so the launch reports plain first-bootstrap progress
        // rather than inventing a breaker state it cannot verify.
        Some(RepositoryPhase::Unknown(_)) => "Initializing",
    }
}

/// The single cap on the strict-retry relaunch backoff (and, through
/// [`strict_retry_holdoff`], the launch gate), shared so the finalize requeue
/// and the gate can never disagree. 1800s (#415, matching the default probe
/// interval): against a paid-per-request object store every relaunch is a
/// cold-cache `kopia repository connect` billed per attempt, so a doomed loop
/// must decay to ~2 attempts/hour — while a healed backend is still noticed
/// within 30 minutes worst case.
pub const STRICT_RETRY_BACKOFF_CAP_SECS: u64 = 1800;

/// Requeue for the strict recycle-retry loop while the backend is unavailable:
/// exponential from 120s, doubling per consecutive failure, capped at
/// [`STRICT_RETRY_BACKOFF_CAP_SECS`] — `(120, 240, 480, 960, 1800, 1800, …)`
/// for inputs `0, 1, 2, 3, 4, …` (negative/zero input → 120s). Bounds
/// multi-day-outage Job churn (~48 Jobs/day worst case instead of 720) while
/// keeping worst-case recovery detection ≤ 30m. The caller passes the number
/// of failures *before* the retry being scheduled (post-fold streak minus
/// one), so the first retry after a fresh failure waits the base 120s.
pub fn strict_retry_backoff(consecutive_failures: i64) -> std::time::Duration {
    const BASE_SECS: u64 = 120;
    // 120 << 4 = 1920 already exceeds the cap, so clamping the exponent at 4
    // keeps the shift small and overflow-free for any i64 input (and any
    // future cap value only needs a clamp bump the test derives).
    let exponent = consecutive_failures.clamp(0, 4) as u32;
    std::time::Duration::from_secs((BASE_SECS << exponent).min(STRICT_RETRY_BACKOFF_CAP_SECS))
}

/// How long a `Degraded` repository must still WAIT before relaunching its
/// strict retry bootstrap Job: `Some(remaining)` to hold (requeue that long),
/// `None` to launch now.
///
/// This launch-side gate is what makes [`strict_retry_backoff`] real. The
/// finalize path's backoff *requeue* alone cannot bound Job churn: the status
/// patch that records the failure (streak++) re-triggers the reconciler through
/// its own primary watch immediately, and `bootstrap_create_due` is
/// unconditionally true for any non-`Ready` phase — so without this gate every
/// retry cycle relaunches the Job the moment the previous one is finalized,
/// regardless of the requeue. Same launch-stamp discipline as
/// [`crate::catalog::scan_requested_due`], keyed on `status.health.lastProbeAt`
/// (which [`failure_streak_health`] stamps on every failure fold — probe,
/// strict, or the result-less recycle route since #415).
///
/// **Fails OPEN** on every edge: not `Degraded`, no recorded failure streak, an
/// absent or unparseable stamp, or an elapsed backoff all mean "launch now" —
/// a malformed value can never wedge the retry loop (this controller is the
/// only writer of the field). A spec change bypasses the gate at the call site
/// (the user changed config and expects an immediate retry).
pub fn strict_retry_holdoff(
    phase_is_degraded: bool,
    consecutive_failures: i64,
    last_failure_at: Option<&str>,
    now: DateTime<Utc>,
) -> Option<std::time::Duration> {
    if !phase_is_degraded || consecutive_failures <= 0 {
        return None;
    }
    let last = DateTime::parse_from_rfc3339(last_failure_at?).ok()?;
    let backoff = strict_retry_backoff(consecutive_failures - 1);
    let backoff_chrono = chrono::Duration::from_std(backoff).ok()?;
    let due = last.with_timezone(&Utc) + backoff_chrono;
    if due <= now {
        None
    } else {
        Some((due - now).to_std().unwrap_or(backoff))
    }
}

/// The consecutive-failure streak attributable to Job-DEADLINE kills, derived
/// from status alone: `consecutive_failures` iff the current `Bootstrapped` or
/// `BackendReachable` `False` condition carries a deadline reason
/// (`BootstrapDeadlineExceeded` / `ProbeDeadlineExceeded`), else `0` — a
/// crash-loop or outage streak must never inflate the deadline.
///
/// Threshold nuance (documented, not a bug): on a bootstrapped repository with
/// the default `failureThreshold: 3`, below-threshold probe failures leave
/// conditions untouched (the debounce), so escalation only engages once the
/// threshold crosses and the deadline reason lands on a condition. The
/// never-bootstrapped recycle route writes its `Bootstrapped=False` reason on
/// failure 1, so there escalation starts from attempt 2.
pub fn timeout_streak(conditions: &[Condition], consecutive_failures: i64) -> i64 {
    let deadline_reasoned = conditions.iter().any(|c| {
        (c.type_ == REPOSITORY_BOOTSTRAPPED_CONDITION || c.type_ == BACKEND_REACHABLE_CONDITION)
            && c.status == "False"
            && (c.reason == BOOTSTRAP_DEADLINE_EXCEEDED_REASON
                || c.reason == PROBE_DEADLINE_EXCEEDED_REASON)
    });
    if deadline_reasoned {
        consecutive_failures.max(0)
    } else {
        0
    }
}

/// The effective bootstrap-Job `activeDeadlineSeconds` under DEADLINE
/// ESCALATION (#414): `base << min(timeout_streak, 4)`, capped at
/// `max(base, STRICT_RETRY_BACKOFF_CAP_SECS)` — the operator applies the
/// "raise activeDeadlineSeconds until one connect succeeds" remediation
/// itself, in lockstep with the relaunch backoff (deadline ladder
/// 120→240→480→960→1800 at the default base), so a slow-but-alive backend
/// self-heals: one longer-deadline connect succeeds, maintenance (exempt from
/// the breaker for deadline degradation) compacts the index, the streak
/// resets, and the deadline returns to base. If even the 1800s rung fails, the
/// backend is genuinely dark and the honest breaker state stands.
///
/// Never reduces: the cap includes `base`, so an explicit user override larger
/// than the escalation cap is respected verbatim. `streak <= 0` → `base`.
///
/// Callers MUST feed the same status-derived value into
/// [`probe_attempt_timeout`] as into the Job's limits — both are computed
/// before the Job is fetched, and the streak only grows between a launch and
/// its poll, so the computed attempt window only ever WIDENS relative to the
/// running Job's real deadline. An attempt window narrower than the Job's
/// deadline would recycle a live Job mid-connect (the #273 class).
pub fn escalated_bootstrap_deadline(base_secs: i64, timeout_streak: i64) -> i64 {
    let exponent = timeout_streak.clamp(0, 4) as u32;
    let cap = (STRICT_RETRY_BACKOFF_CAP_SECS as i64).max(base_secs);
    base_secs.saturating_mul(1_i64 << exponent).min(cap)
}

/// Whether the repository's backend is CONFIRMED down or wiped: a
/// `BackendReachable=False` condition whose reason is `BackendUnreachable`
/// (the probe's connect verdict says the backend is not answering) or
/// `RepositoryVanished` (the backend answers but the kopia repository is
/// gone). A deny-list on purpose: a deadline-killed probe
/// (`ProbeDeadlineExceeded`, #414) says "connect slower than the Job
/// deadline", which is NOT confirmation of an outage — and any future reason
/// passes through as not-confirmed by construction, so the maintenance gate
/// can never silently widen its own deny-list.
pub fn backend_confirmed_down(conditions: &[Condition]) -> bool {
    conditions
        .iter()
        .find(|c| c.type_ == BACKEND_REACHABLE_CONDITION)
        .is_some_and(|c| {
            c.status == "False"
                && (c.reason == BACKEND_UNREACHABLE_REASON
                    || c.reason == REPOSITORY_VANISHED_REASON)
        })
}

/// Whether a `Maintenance` may spawn its mover Job against this repository —
/// the G7 gate's predicate (issue #413).
///
/// Keyed on **bootstrapped-before** (`status.uniqueId` set), NOT on
/// `phase == Ready`: an already-bootstrapped repository that went `Degraded`
/// *because* its index blobs need compacting (the probe deadline-kill spiral)
/// must still receive maintenance — maintenance IS the cure, and the
/// maintenance Job's own deadline is the 48h mover default, not the probe's
/// 120s. Deferring is reserved for the states where a maintenance pod is
/// doomed or dangerous:
///
/// - never bootstrapped (`Pending`/`Initializing`, or no `uniqueId`) — there
///   is nothing to maintain yet, spawning just produces a doomed pod;
/// - `Degraded` with the backend CONFIRMED unreachable or the repository
///   vanished ([`backend_confirmed_down`]) — the #345 breaker semantics;
/// - terminal `Failed` — the verdict (bad credentials, locked, …) dooms a
///   maintenance connect identically;
/// - `Unknown` — a newer controller's phase; consumers must hold, not proceed.
///
/// A `Degraded` repo whose mover merely crash-loops (`BootstrapJobFailed`,
/// OOM, bad image — no `BackendReachable=False` written) still gets
/// maintenance: the Jobs are bounded (deterministic per-slot names +
/// single-flight) and may well succeed. Exhaustive over [`RepositoryPhase`].
pub fn maintenance_may_proceed(
    phase: Option<&RepositoryPhase>,
    unique_id: Option<&str>,
    conditions: &[Condition],
) -> bool {
    match phase {
        Some(RepositoryPhase::Ready) => true,
        Some(RepositoryPhase::Degraded) => {
            unique_id.is_some() && !backend_confirmed_down(conditions)
        }
        Some(RepositoryPhase::Pending)
        | Some(RepositoryPhase::Initializing)
        | Some(RepositoryPhase::Failed)
        | Some(RepositoryPhase::Unknown(_))
        | None => false,
    }
}

#[cfg(test)]
mod tests;
