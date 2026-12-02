//! GFS `Retention` and the deletion-policy family (`DeletionPolicy`, the cascade
//! policies, `DeletionProtectionSpec`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// GFS retention policy — how many snapshots to keep per time bucket.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Retention {
    /// Keep the N most-recent snapshots regardless of age.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_latest: Option<u32>,
    /// Keep one snapshot per hour for the most-recent N hours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_hourly: Option<u32>,
    /// Keep one snapshot per day for the most-recent N days.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_daily: Option<u32>,
    /// Keep one snapshot per week for the most-recent N weeks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_weekly: Option<u32>,
    /// Keep one snapshot per month for the most-recent N months.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_monthly: Option<u32>,
    /// Keep one snapshot per year for the most-recent N years.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_annual: Option<u32>,
}

/// Lifecycle of the underlying kopia snapshot when its `Snapshot` CR is deleted.
/// Produced backups default to `Delete`; discovered snapshots are forced to `Retain`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum DeletionPolicy {
    /// Finalizer runs `kopia snapshot delete <id>` then removes the finalizer; default for produced snapshots.
    #[default]
    Delete,
    /// CR is removed; the kopia snapshot stays. Forced for discovered snapshots.
    Retain,
    /// CR is removed without contacting the repository at all (escape hatch).
    Orphan,
}

/// What happens to a repository's snapshots when a consuming **namespace** is deleted; default `Orphan`.
///
/// ```
/// use kopiur_api::common::NamespaceDeletePolicy;
///
/// // Fail-safe: a deleted namespace orphans (keeps) snapshots by default.
/// assert_eq!(NamespaceDeletePolicy::default(), NamespaceDeletePolicy::Orphan);
/// // Bare PascalCase strings (plain unit enum).
/// assert_eq!(serde_json::to_value(NamespaceDeletePolicy::Delete).unwrap(), "Delete");
/// ```
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum NamespaceDeletePolicy {
    /// Release ownership without deleting the kopia snapshots; the fail-safe default.
    #[default]
    Orphan,
    /// Cascade: each `Snapshot`'s own `deletionPolicy` applies when the namespace is deleted.
    Delete,
}

/// What the deletion of a `SnapshotSchedule` does to the `Snapshot` CRs it
/// produced (which Kubernetes GC cascade-deletes via their ownerReference).
/// Default `Retain`: the CRs are removed but their kopia snapshots survive and
/// the catalog rediscovers them as `origin: discovered`. `Delete` opts into the
/// cascade: each Snapshot's own `deletionPolicy` applies.
///
/// Deliberately 2-variant (not reusing [`DeletionPolicy`]): an `Orphan` in
/// cascade position would differ from `Retain` only in per-CR event/metric
/// bookkeeping — an invalid state made unrepresentable. The guard's `Retain`
/// is exactly `DeletionPolicy::Retain`'s semantics (CR removed, kopia snapshot
/// stays, catalog rediscovers it), deliberately NOT the `Orphan` event storm
/// (no per-CR "orphaned" event/metric for every produced Snapshot).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum ScheduleDeletePolicy {
    /// Keep the kopia snapshots: a produced Snapshot whose effective
    /// deletionPolicy is `Delete` is downgraded to retain when its owning
    /// schedule is gone (the fail-safe default).
    #[default]
    Retain,
    /// Cascade: each produced Snapshot's own `deletionPolicy` applies even when
    /// the owning schedule is gone (subject to the mass-deletion breaker).
    Delete,
}

/// What the deletion of a `SnapshotPolicy` does to the `Snapshot` CRs carrying
/// its config label (the recipe's produced/adopted rows — NOT its kopia
/// snapshot history in the abstract, which is exactly what `Retain` preserves).
/// Default `Retain`: the CRs are removed but every kopia snapshot survives
/// (rediscoverable/adoptable by a future `SnapshotPolicy`, including this one
/// re-created). `Delete` opts into the cascade: each CR's own `deletionPolicy`
/// applies, as EXTERNAL deletions subject to the per-repository mass-deletion
/// breaker (`deletionProtection.threshold`).
///
/// Deliberately 2-variant (not reusing [`DeletionPolicy`]), mirroring
/// [`ScheduleDeletePolicy`]: an `Orphan` in cascade position would differ from
/// `Retain` only in per-CR event/metric bookkeeping — an invalid state made
/// unrepresentable. The guard's `Retain` is exactly `DeletionPolicy::Retain`'s
/// semantics (CR removed, kopia snapshot stays, catalog rediscovers it),
/// deliberately NOT the `Orphan` event storm (no per-CR "orphaned" event/metric
/// for every one of a deleted policy's Snapshots). Not [`ScheduleDeletePolicy`]
/// itself: that type's doc contract is schedule-specific (its `Delete` arm talks
/// about a *schedule* being gone/replaced), and a `SnapshotPolicy` deletion is a
/// distinct trigger with its own semantics worth documenting on its own type.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum PolicyDeletePolicy {
    /// Keep the kopia snapshots: a Snapshot whose effective deletionPolicy is
    /// `Delete` is downgraded to retain when its owning `SnapshotPolicy` is gone
    /// (the fail-safe default).
    #[default]
    Retain,
    /// Cascade: each Snapshot's own `deletionPolicy` applies even though the
    /// owning `SnapshotPolicy` is gone (subject to the mass-deletion breaker).
    Delete,
}

/// Mass-deletion circuit breaker for this repository's Snapshots.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeletionProtectionSpec {
    /// Pending EXTERNAL destructive Snapshot deletions (deletionTimestamp set,
    /// effective deletionPolicy Delete, not operator-pruned) that trip the
    /// breaker for this repository: at or above this, those deletions are HELD
    /// (finalizers wait) until acknowledged via the
    /// `kopiur.home-operations.com/allow-mass-deletion` annotation.
    /// `0` disables the breaker. Default 10.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default = "default_mass_deletion_threshold")]
    pub threshold: Option<u32>,
}

/// schemars default for [`DeletionProtectionSpec::threshold`] —
/// [`DEFAULT_MASS_DELETION_THRESHOLD`](crate::consts::DEFAULT_MASS_DELETION_THRESHOLD)
/// (`10`), matching `effective_mass_deletion_threshold`'s absent→CONST
/// resolution. Returns the field's `Option` type so schemars 1 emits the
/// schema `default:`.
fn default_mass_deletion_threshold() -> Option<u32> {
    Some(crate::consts::DEFAULT_MASS_DELETION_THRESHOLD)
}

/// serde/schemars `default` for the repository `on_namespace_delete` field —
/// `Orphan` (ADR-0005 §5). A named fn so it backs BOTH `#[serde(default = ...)]`
/// and `#[schemars(default = ...)]`, emitting a real OpenAPI `default:`.
pub(crate) fn default_namespace_delete_policy() -> NamespaceDeletePolicy {
    NamespaceDeletePolicy::Orphan
}
