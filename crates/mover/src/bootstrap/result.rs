//! The [`BootstrapResult`] wire type the mover writes into the work-spec
//! `ConfigMap`, its constructors (success, kopia/mover failure, and the
//! kopiur-policy sentinels), and the result-size backstop.

use kopiur_kopia::{KopiaError, SnapshotListEntry};
use serde::{Deserialize, Serialize};

use super::{
    BOOTSTRAP_INTERNAL_INCONSISTENCY_CLASS, REPOSITORY_NOT_INITIALIZED_CLASS,
    REPOSITORY_NOT_INITIALIZED_MESSAGE, REPOSITORY_REINITIALIZE_BLOCKED_CLASS,
    SEED_INCOMPLETE_CLASS, SEED_LEFT_EMPTY_CLASS, SEED_LEFT_EMPTY_MESSAGE, SEED_SOURCE_EMPTY_CLASS,
    SEED_SOURCE_EMPTY_MESSAGE, SEED_SOURCE_NOT_FOUND_CLASS, SEED_SOURCE_NOT_FOUND_MESSAGE,
    SeedOutcome,
};
use crate::status::{FailureBlock, failure_block_from_kopia};

// Doc-link targets only (rustdoc resolves intra-doc links in this scope).
#[cfg(doc)]
use super::catalog::slim_catalog_entry;
#[cfg(doc)]
use super::{
    MAX_RETURNED_SNAPSHOTS, apply_foreign_prefilter, prepare_catalog_entries,
    reinitialize_blocked_message,
};

/// Conservative byte budget for the serialized `result.json` value the mover
/// writes into the bootstrap `ConfigMap`. The apiserver rejects a ConfigMap whose
/// TOTAL size exceeds ~1 MiB (etcd's object limit); `result.json` is the only data
/// key (the work-spec rides the Job env since PR #225), so this leaves ample room
/// for the object's metadata/envelope. See [`enforce_result_size_budget`].
pub const RESULT_SIZE_BUDGET_BYTES: usize = 900 * 1024;

/// Backstop for the ConfigMap 1 MiB limit (issue #237): if the serialized `result`
/// would still exceed `budget_bytes` (e.g. pathologically long identity paths, a
/// large membership digest, or a future field growth that [`slim_catalog_entry`]
/// no longer covers), drop trailing `snapshots` entries until it fits, flagging
/// [`BootstrapResult::snapshots_truncated`]. Pure and deterministic; returns the
/// (possibly trimmed) result.
///
/// It trims **only** `snapshots`. Because [`prepare_catalog_entries`] orders the
/// window fairly (every identity's newest first), the tail it drops is the
/// oldest history of the busiest identities, and what survives is still a
/// prefix of the fair window. Everything describing the FULL listing is left
/// untouched: `snapshot_count`, `logical_bytes`, and the membership digest
/// [`BootstrapResult::listed_ids`] — the digest reserves its own budget
/// ([`crate::digest::DIGEST_BUDGET_BYTES`], well under `budget_bytes`) and is
/// never trimmed, since a partial digest would read as "absent" for listed ids.
pub fn enforce_result_size_budget(
    mut result: BootstrapResult,
    budget_bytes: usize,
) -> BootstrapResult {
    let serialized_len =
        |r: &BootstrapResult| serde_json::to_string(r).map(|s| s.len()).unwrap_or(0);
    // Drop trailing entries in shrinking chunks until it fits (or none remain).
    // Re-measuring per round converges quickly since entries are near-uniform size.
    while !result.snapshots.is_empty() && serialized_len(&result) > budget_bytes {
        let len = result.snapshots.len();
        let drop = (len / 8).max(1);
        result.snapshots.truncate(len.saturating_sub(drop));
        result.snapshots_truncated = true;
    }
    result
}

/// The outcome of a bootstrap run, serialized into the work-spec `ConfigMap`.
///
/// Constructed via [`BootstrapResult::ready`] (success) or
/// [`BootstrapResult::failed`] (a [`kopiur_kopia::KopiaError`]); it round-trips
/// through serde for the controller to read back:
///
/// ```
/// use kopiur_mover::bootstrap::BootstrapResult;
///
/// let r =
///     BootstrapResult::ready(true, Some("deadbeef".into()), Some(3), vec![], false, 0, Some(7));
/// assert!(r.success && r.created);
/// assert_eq!(r.unique_id.as_deref(), Some("deadbeef"));
/// assert_eq!(r.snapshot_count, Some(3));
/// assert_eq!(r.index_blob_count, Some(7));
///
/// let json = serde_json::to_string(&r).unwrap();
/// let back: BootstrapResult = serde_json::from_str(&json).unwrap();
/// assert_eq!(back, r);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapResult {
    /// Whether connect/create succeeded and the repository is usable.
    pub success: bool,
    /// `true` when this run created a new repository (vs adopting an existing
    /// one). Drives the controller's "created" vs "connected" event.
    #[serde(default)]
    pub created: bool,
    /// The repository's stable kopia unique id (on success).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unique_id: Option<String>,
    /// Total snapshots in the repository (authoritative; not affected by the
    /// returned-entries cap OR the foreign-suffix prefilter). `None` means the
    /// listing DID NOT RUN this run (a `probe_only` bootstrap, #414 — the
    /// listing is the O(snapshots) step a health probe doesn't need): the
    /// controller must then leave `storageStats.snapshotCount` and the
    /// discovered-Snapshot catalog untouched. Never `None` on a run that
    /// listed — old movers always wrote the field, and only a new controller
    /// ever arms `probe_only`, so version skew cannot produce a false `None`
    /// on a listing run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_count: Option<i64>,
    /// Snapshot entries for the controller to materialize as discovered Snapshots.
    /// Empty when `scanCatalog` was off. Otherwise the fair window from
    /// [`prepare_catalog_entries`]: prefiltered, ordered newest-first round-robin
    /// across identities, capped to [`MAX_RETURNED_SNAPSHOTS`], and possibly
    /// tail-trimmed further by [`enforce_result_size_budget`]. Each identity's
    /// share is a newest-first prefix of its history (new movers only — an old
    /// mover's window is kopia's raw oldest-first order).
    #[serde(default)]
    pub snapshots: Vec<SnapshotListEntry>,
    /// `true` when `snapshots` is not the whole post-prefilter listing — it was
    /// capped to [`MAX_RETURNED_SNAPSHOTS`] or trimmed by
    /// [`enforce_result_size_budget`]. The controller then relies on
    /// `listed_ids` to decide absence.
    #[serde(default)]
    pub snapshots_truncated: bool,
    /// Entries dropped by [`apply_foreign_prefilter`] BEFORE the
    /// [`MAX_RETURNED_SNAPSHOTS`] cap was applied (multi-cluster shared repo). `0`
    /// when the prefilter was off (`catalog_foreign_prefilter_cluster: None`). The
    /// controller's total foreign count is this value PLUS its own controller-side
    /// `ForeignIgnored`/foreign-classified decisions over the (already-filtered)
    /// returned entries — never double-counted, since a dropped entry never
    /// reaches the controller at all. Absent on old work-mover results (serde
    /// default).
    #[serde(default)]
    pub foreign_suffix_dropped: i64,
    /// Membership set over EVERY listed snapshot id — after the foreign-suffix
    /// prefilter, BEFORE the materialization cap (issue #476). Written on every
    /// `scan_catalog` run, so the controller can tell an id that fell outside
    /// the capped `snapshots` window from one deleted repository-side, and keep
    /// absence expiry on for repositories larger than the window. `None` when
    /// the catalog wasn't scanned, the listing exceeded the digest's ceiling
    /// ([`crate::digest::DIGEST_WIDTHS`]), or the mover predates the field —
    /// the controller then treats a truncated result as membership-unknown.
    /// Never trimmed by [`enforce_result_size_budget`]: it reserves its budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listed_ids: Option<crate::digest::ListedIds>,
    /// Logical bytes under management over the FULL post-prefilter listing
    /// (the newest snapshot's size per source), so `storageStats.totalSizeBytes`
    /// does not under-count sources outside the capped window. `None` when the
    /// catalog wasn't scanned or the mover predates the field; the controller
    /// then falls back to computing it from `snapshots`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_bytes: Option<i64>,
    /// Count of content-index blobs (`kopia index list`), when it could be read.
    /// Best-effort: `None` if the query failed (the controller then leaves the
    /// prior `status.storageStats.indexBlobCount` untouched). The controller
    /// warns when this crosses `spec.health.indexBlobWarnThreshold`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_blob_count: Option<i64>,
    /// The epoch parameters the repository reports (`repository status`), for the
    /// controller to mirror into `status.parameters.epoch` (#258). Best-effort: `None` when
    /// the status could not be read or the format predates epoch indexes. This is what
    /// makes the set-parameters apply honest — it is deliberately non-fatal, so a failed
    /// apply must remain VISIBLE as drift from `spec` rather than silently doing nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<kopiur_api::repository::ObservedEpochParameters>,
    /// Why `kopia repository set-parameters` did not apply, when it was asked to and
    /// failed (#258). `None` means "nothing to do, or it worked".
    ///
    /// The apply is deliberately best-effort — a bad parameter must not take an otherwise
    /// healthy repository to `Failed`, matching the maintenance-owner restamp the mover's
    /// bootstrap flow runs just before it (`flow::bootstrap::observe::restamp_existing_owner`
    /// in the mover binary). But best-effort must not mean SILENT: without this the only trace is a
    /// mover log line nobody reads and a `status.parameters.epoch` that quietly disagrees
    /// with `spec`. The controller turns this into a Warning event on the repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch_error: Option<String>,
    /// The blob retention the repository reports (`repository status`), for the controller
    /// to mirror into `status.parameters.blobRetention` (#332). Same best-effort contract as
    /// `epoch`: `None` when the status could not be read.
    ///
    /// There is deliberately no `blob_retention_error` sibling — epoch tuning and blob
    /// retention are applied by ONE `set-parameters` command, so they fail together and
    /// `epoch_error` carries the single reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_retention: Option<kopiur_api::repository::ObservedBlobRetention>,
    /// What `spec.seed` did on this run (issue #380), or `None` when the work
    /// spec armed no seed. On a seed-armed run this doubles as the controller's
    /// **mover-skew acknowledgment**: a success WITHOUT it means an older mover
    /// image dropped the unknown `seed` field and initialized an empty
    /// repository instead — see [`SeedOutcome`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<SeedOutcome>,
    /// Structured failure block on `success == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<FailureBlock>,
}

impl BootstrapResult {
    /// A successful bootstrap outcome. `snapshot_count: None` = the catalog
    /// listing did not run (a `probe_only` bootstrap).
    pub fn ready(
        created: bool,
        unique_id: Option<String>,
        snapshot_count: Option<i64>,
        snapshots: Vec<SnapshotListEntry>,
        snapshots_truncated: bool,
        foreign_suffix_dropped: i64,
        index_blob_count: Option<i64>,
    ) -> Self {
        BootstrapResult {
            success: true,
            created,
            unique_id,
            snapshot_count,
            snapshots,
            snapshots_truncated,
            foreign_suffix_dropped,
            listed_ids: None,
            logical_bytes: None,
            index_blob_count,
            epoch: None,
            epoch_error: None,
            blob_retention: None,
            seed: None,
            failure: None,
        }
    }

    /// Attach the epoch parameters observed at the end of the bootstrap. Separate from
    /// [`BootstrapResult::ready`] rather than an eighth positional argument to it — the
    /// call site is already at the limit of what a positional list can carry legibly.
    pub fn with_epoch(
        mut self,
        epoch: Option<kopiur_api::repository::ObservedEpochParameters>,
        epoch_error: Option<String>,
    ) -> Self {
        self.epoch = epoch;
        self.epoch_error = epoch_error;
        self
    }

    /// Attach the catalog membership digest and full-listing logical bytes
    /// (issue #476). A sibling of [`BootstrapResult::with_epoch`] for the same
    /// reason: the positional list of [`BootstrapResult::ready`] is full.
    pub fn with_catalog_membership(
        mut self,
        listed_ids: Option<crate::digest::ListedIds>,
        logical_bytes: Option<i64>,
    ) -> Self {
        self.listed_ids = listed_ids;
        self.logical_bytes = logical_bytes;
        self
    }

    /// Attach the blob retention observed at the end of the bootstrap (#332). A sibling of
    /// [`BootstrapResult::with_epoch`] rather than two more positional arguments to it, for
    /// the same reason that one exists.
    pub fn with_blob_retention(
        mut self,
        blob_retention: Option<kopiur_api::repository::ObservedBlobRetention>,
    ) -> Self {
        self.blob_retention = blob_retention;
        self
    }

    /// A terminal-failure outcome carrying the kopia error class + stderr tail.
    pub fn failed(err: &KopiaError) -> Self {
        BootstrapResult::with_failure(failure_block_from_kopia(err))
    }

    /// A terminal-failure outcome carrying a typed [`crate::error::MoverError`].
    ///
    /// The sibling of [`Self::failed`] for the bootstrap failures that are NOT
    /// kopia invocations — a seed whose source credentials could not be staged,
    /// or whose source password env is unset. Class, retry hint and message all
    /// come from the error itself (`From<&MoverError> for FailureBlock`), so
    /// they cannot drift from each other.
    pub fn from_mover_error(err: &crate::error::MoverError) -> Self {
        BootstrapResult::with_failure(FailureBlock::from(err))
    }

    /// The one place a FAILED [`BootstrapResult`] is built. Every failure
    /// constructor funnels through it so a new one cannot forget a field — and
    /// so the "a failed run reports no seed outcome" rule below has a single
    /// site rather than one copy per class.
    pub(super) fn with_failure(failure: FailureBlock) -> Self {
        BootstrapResult {
            success: false,
            created: false,
            unique_id: None,
            snapshot_count: None,
            snapshots: Vec::new(),
            snapshots_truncated: false,
            foreign_suffix_dropped: 0,
            listed_ids: None,
            logical_bytes: None,
            index_blob_count: None,
            epoch: None,
            epoch_error: None,
            blob_retention: None,
            // A FAILED seed carries no outcome: the mover-skew guard only needs
            // an acknowledgment on the SUCCESS path (a failure already stops the
            // controller from reporting a Ready — and empty — repository), and a
            // half-populated outcome would read as a seed that partly worked.
            seed: None,
            failure: Some(failure),
        }
    }

    /// A terminal-failure outcome for "connect found no repository and
    /// `spec.create.enabled` is false". Unlike [`BootstrapResult::failed`] (which
    /// relays a kopia error class), this carries the
    /// [`REPOSITORY_NOT_INITIALIZED_CLASS`] sentinel + a fixed actionable message so
    /// the controller renders a dedicated `RepositoryNotInitialized` reason telling
    /// the operator to enable create — not a bare, confusing `NotFound`. Never
    /// retryable: it needs a spec change.
    pub fn not_initialized() -> Self {
        BootstrapResult::sentinel(
            REPOSITORY_NOT_INITIALIZED_CLASS,
            REPOSITORY_NOT_INITIALIZED_MESSAGE.to_string(),
            false,
        )
    }

    /// A terminal-failure outcome for "connect found no repository and this
    /// object was once `Ready`" ([`REPOSITORY_REINITIALIZE_BLOCKED_CLASS`], issue
    /// #435). Never retryable: nothing at the backend will change on its own, and
    /// the only ways out are a human ack or a restored backend — both of which
    /// re-trigger the reconciler.
    ///
    /// `message` must come from [`reinitialize_blocked_message`] so the Job path
    /// and the controller's in-process path stay byte-identical.
    pub fn reinitialize_blocked(message: String) -> Self {
        BootstrapResult::sentinel(REPOSITORY_REINITIALIZE_BLOCKED_CLASS, message, false)
    }

    /// A terminal-failure outcome for a KOPIUR-decided (non-kopia) bootstrap
    /// verdict: a fixed sentinel `class` plus an actionable `message` the
    /// controller renders verbatim as a condition. `retry_recommended` says
    /// whether re-running the same pod could succeed without a spec change.
    ///
    /// One constructor for all of them so a new sentinel cannot forget a field
    /// (every seed failure class and [`Self::not_initialized`] go through it).
    fn sentinel(class: &str, message: String, retry_recommended: bool) -> Self {
        BootstrapResult::with_failure(FailureBlock {
            kopia_error_class: class.to_string(),
            message,
            stderr_tail: None,
            exit_code: None,
            retry_recommended,
            // A synthesized outcome, not a kopia invocation failure — the call
            // itself succeeded in reporting the state we refuse.
            op: None,
        })
    }

    /// A terminal-failure outcome for a broken internal invariant
    /// ([`BOOTSTRAP_INTERNAL_INCONSISTENCY_CLASS`]). `detail` names the
    /// contradiction; it is a fixed, per-call-site string, never a per-attempt
    /// value, because the controller renders the message verbatim as a
    /// condition.
    pub fn internal_inconsistency(detail: &str) -> Self {
        BootstrapResult::sentinel(
            BOOTSTRAP_INTERNAL_INCONSISTENCY_CLASS,
            format!(
                "{detail}. This is a kopiur bug, not a repository problem, and retrying will \
                 not help. Fix: report it with the bootstrap Job's pod logs and the \
                 repository's spec"
            ),
            false,
        )
    }

    /// A terminal-failure outcome for "`spec.seed`'s source backend answered but
    /// holds no kopia repository" ([`SEED_SOURCE_NOT_FOUND_CLASS`]). Retryable:
    /// the source may simply not exist YET (a replication that has not run), and
    /// the controller's recycle arm relaunches the bootstrap every ~2 minutes —
    /// which is the promptness disaster recovery wants.
    pub fn seed_source_not_found() -> Self {
        BootstrapResult::sentinel(
            SEED_SOURCE_NOT_FOUND_CLASS,
            SEED_SOURCE_NOT_FOUND_MESSAGE.to_string(),
            true,
        )
    }

    /// A terminal-failure outcome for "`spec.seed`'s source holds zero snapshots
    /// and `allowEmptySource` is false" ([`SEED_SOURCE_EMPTY_CLASS`]). Retryable
    /// for the same reason as [`Self::seed_source_not_found`]: a mirror that
    /// fills up later seeds on the next pass with no further action.
    pub fn seed_source_empty() -> Self {
        BootstrapResult::sentinel(
            SEED_SOURCE_EMPTY_CLASS,
            SEED_SOURCE_EMPTY_MESSAGE.to_string(),
            true,
        )
    }

    /// A terminal-failure outcome for "a seed was armed but this repository is
    /// initialized and empty" ([`SEED_LEFT_EMPTY_CLASS`]). Retryable **under the
    /// resume contract** — see that constant.
    pub fn seed_left_empty() -> Self {
        BootstrapResult::sentinel(
            SEED_LEFT_EMPTY_CLASS,
            SEED_LEFT_EMPTY_MESSAGE.to_string(),
            true,
        )
    }

    /// A terminal-failure outcome for a migrate-mode seed whose post-verify
    /// found snapshots missing at the destination ([`SEED_INCOMPLETE_CLASS`]).
    ///
    /// Unlike its two siblings the message interpolates counts and a bounded
    /// sample, because *which* snapshots did not arrive is the whole diagnostic
    /// — and unlike a per-attempt temp filename, those values are stable
    /// properties of the copy rather than of the pod.
    /// `reported` is what kopia said about it
    /// ([`migrate_problems`](crate::error::migrate_problems)).
    pub fn seed_incomplete(missing: usize, expected: usize, sample: &str, reported: &str) -> Self {
        BootstrapResult::sentinel(
            SEED_INCOMPLETE_CLASS,
            format!(
                "seeding is incomplete: {missing} of {expected} snapshot(s) did not arrive. \
                 {reported}. Missing (up \
                 to {cap} shown): {sample}. Retried automatically; only missing snapshots are \
                 copied. If it never converges, check the source with `kopia snapshot verify`",
                cap = crate::error::MISSING_SAMPLE_CAP
            ),
            true,
        )
    }

    /// Attach the [`SeedOutcome`] for a seed-armed run. Separate from
    /// [`BootstrapResult::ready`] for the same reason
    /// [`BootstrapResult::with_epoch`] is: the positional list is already at the
    /// limit of what stays legible.
    ///
    /// MUST be called on every seed-armed success — including the
    /// already-initialized no-op — or the controller treats the result as
    /// written by a mover too old to understand `spec.seed` (see [`SeedOutcome`]).
    pub fn with_seed(mut self, seed: Option<SeedOutcome>) -> Self {
        self.seed = seed;
        self
    }
}
