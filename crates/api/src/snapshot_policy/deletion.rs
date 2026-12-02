//! `SnapshotPolicy.spec.deletion` — the cascade policy for the `Snapshot`s a
//! recipe produced.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Deletion semantics for the `Snapshot`s carrying a `SnapshotPolicy`'s config
/// label (sub-object per docs/src/content/docs/dev/api-conventions.md §4 so future deletion
/// knobs slot in without API breakage). Mirrors `SnapshotSchedule`'s
/// [`ScheduleDeletionSpec`](crate::snapshot_schedule::ScheduleDeletionSpec).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PolicyDeletionSpec {
    /// Consulted by the Snapshot finalizer when the deletion is external and the
    /// owning `SnapshotPolicy` is gone. Absent resolves to `Retain`.
    #[serde(default = "default_on_policy_delete")]
    #[schemars(default = "default_on_policy_delete")]
    pub on_policy_delete: crate::common::PolicyDeletePolicy,
}

fn default_on_policy_delete() -> crate::common::PolicyDeletePolicy {
    crate::common::PolicyDeletePolicy::Retain
}

/// The effective cascade policy for a `SnapshotPolicy`: `spec.deletion.onPolicyDelete`
/// when the sub-object is present, else `Retain`. (A default nested under an
/// ABSENT optional sub-object does not materialize server-side — every read
/// goes through this resolver.)
pub fn effective_on_policy_delete(
    deletion: Option<&PolicyDeletionSpec>,
) -> crate::common::PolicyDeletePolicy {
    deletion.map(|d| d.on_policy_delete).unwrap_or_default()
}
