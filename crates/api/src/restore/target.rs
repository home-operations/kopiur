//! `Restore.spec.target` — where a restore writes (a new PVC, an existing PVC,
//! a passive populator, or a workload exec).

use crate::common::{ObjectRef, PvcAccessMode};
use crate::snapshot_policy::StreamExec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Where to restore to; exactly one variant.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum RestoreTarget {
    /// Operator creates the PVC.
    Pvc(PvcTemplate),
    /// Write into an existing PVC.
    PvcRef(ObjectRef),
    /// Passive populator mode: the restore is claimed by a PVC's `spec.dataSourceRef`.
    Populator(PopulatorTarget),
    /// Stream one virtual file out of the snapshot into a command's stdin in a
    /// running Pod — the companion of a `stream` backup source (e.g. feeding a
    /// `pg_dumpall` artifact back through `psql`). Writes no PVC.
    StreamExec(StreamExecTarget),
}

impl RestoreTarget {
    /// Stable discriminant string for status/metrics.
    ///
    /// ```
    /// use kopiur_api::common::ObjectRef;
    /// use kopiur_api::restore::RestoreTarget;
    ///
    /// let into_existing = RestoreTarget::PvcRef(ObjectRef { name: "data".into(), namespace: None });
    /// assert_eq!(into_existing.kind_str(), "PvcRef");
    ///
    /// // Externally tagged: `{ pvc: {...} }` selects the create-PVC variant.
    /// let created: RestoreTarget =
    ///     serde_json::from_value(serde_json::json!({ "pvc": { "name": "restored" } })).unwrap();
    /// assert_eq!(created.kind_str(), "Pvc");
    /// ```
    pub fn kind_str(&self) -> &'static str {
        match self {
            RestoreTarget::Pvc(_) => "Pvc",
            RestoreTarget::PvcRef(_) => "PvcRef",
            RestoreTarget::Populator(_) => "Populator",
            RestoreTarget::StreamExec(_) => "StreamExec",
        }
    }
}

/// Feed one virtual file from the snapshot into a command's stdin, in exactly one
/// running Pod.
///
/// The reverse of a `stream` backup source. Deliberately opt-in and deliberately
/// blunt: it runs whatever you name against whatever the selector matches, so point
/// it at a scratch or otherwise prepared database, never at a live production Pod
/// you are not willing to overwrite.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StreamExecTarget {
    /// Which virtual file inside the snapshot to read back — the `fileName` the
    /// backup's stream source used (e.g. `postgres.sql`).
    #[schemars(length(min = 1, max = 255))]
    pub file_name: String,
    /// Where to send it: the command receives the file's bytes on stdin.
    pub workload_exec: StreamExec,
}

/// Passive-populator target marker; its presence selects populator mode.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PopulatorTarget {}

/// Template for a PVC the operator creates as the restore target.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PvcTemplate {
    /// Name of the PVC to create.
    pub name: String,
    /// StorageClass for the new PVC; absent uses the cluster default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class_name: Option<String>,
    /// Requested size of the new PVC (e.g. `100Gi`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<String>,
    /// Access modes for the new PVC; empty defaults to `[ReadWriteOnce]`. Closed
    /// enum in the schema; a non-canonical value persisted before enforcement
    /// decodes as [`PvcAccessMode::Unknown`] and is rejected per-CR with the
    /// value quoted (webhook + reconciler, via `validate_access_modes`) instead
    /// of poisoning the typed watcher.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub access_modes: Vec<PvcAccessMode>,
}
