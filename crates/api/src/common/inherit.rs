//! `inheritSecurityContextFrom`: where a mover borrows its security identity from.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Selects workload pods by label.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PodSelector {
    /// Label selector matching the workload pod(s) to read context/hooks from.
    pub pod_selector: LabelSelector,
    /// Which container within the matched pod; absent uses the first/only container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
}

/// Where the mover copies its security context from instead of an explicit context.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum InheritSecurityContextFrom {
    /// Inherit from workload pod(s) matched by an explicit label selector (backup or restore).
    WorkloadSelector(PodSelector),
    /// Backup sources only: auto-derive the workload from the PVC this snapshot backs up.
    PvcConsumer(PvcConsumerInherit),
    /// Restores only: inherit the identity RECORDED on the backup itself
    /// (`Snapshot.status.recorded`, decoded from the `kopiur-meta` kopia tag) —
    /// uid/gid/fsGroup the backup mover actually ran as. Needs no live workload
    /// pod, so it works on a rebuilt cluster and with `target.populator`.
    /// Rejected at admission on SnapshotPolicy/Maintenance (backups read the
    /// live workload; maintenance has no snapshot). Write it as `snapshot: {}`
    /// (an empty sub-object) — a bare `snapshot:` is null and rejected.
    Snapshot(SnapshotInherit),
}

/// Tuning for [`InheritSecurityContextFrom::Snapshot`]. Empty today; a
/// sub-object (like [`PopulatorTarget`](crate::restore::PopulatorTarget)) so
/// future knobs slot in without API breakage.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotInherit {}

/// Tuning for [`InheritSecurityContextFrom::PvcConsumer`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PvcConsumerInherit {
    /// Which container within the matched consumer pod to inherit from; absent uses the first/only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
}
