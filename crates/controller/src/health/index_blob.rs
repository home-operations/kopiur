//! Index-blob health: classify the content-index blob count, pick the freshest
//! observation, and fold it into the `IndexBlobHealth` condition.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::common::parse_rfc3339_utc;

use kopiur_api::repository::StorageStats;

use crate::consts::INDEX_BLOB_HEALTH_CONDITION;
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
            // An unparseable stamp loses the comparison rather than abort the reconcile.
            let newer = match (r.1.and_then(parse_rfc3339_utc), parse_rfc3339_utc(m.1)) {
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
