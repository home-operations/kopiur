//! `Restore.spec.source` — where a restore reads from (snapshotRef, fromPolicy,
//! or a raw kopia identity).

use crate::common::ObjectRef;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Where to restore from; exactly one variant.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum RestoreSource {
    /// A `Snapshot` CR (scheduled, manual, or discovered).
    SnapshotRef(ObjectRef),
    /// A `SnapshotPolicy` CR, resolved via identity even with no `Snapshot` CR present (deploy-or-restore).
    FromPolicy(FromPolicy),
    /// A raw kopia identity (foreign writers / aged-out catalog); requires `spec.repository`.
    Identity(IdentitySource),
}

impl RestoreSource {
    /// Stable discriminant string for status/metrics.
    ///
    /// ```
    /// use kopiur_api::common::ObjectRef;
    /// use kopiur_api::restore::RestoreSource;
    ///
    /// let src = RestoreSource::SnapshotRef(ObjectRef { name: "pg-20260524".into(), namespace: None });
    /// assert_eq!(src.kind_str(), "SnapshotRef");
    ///
    /// // Externally tagged: each variant deserializes under its own camelCase key.
    /// let from_cfg: RestoreSource =
    ///     serde_json::from_value(serde_json::json!({ "fromPolicy": { "name": "pg" } })).unwrap();
    /// assert_eq!(from_cfg.kind_str(), "FromPolicy");
    /// ```
    pub fn kind_str(&self) -> &'static str {
        match self {
            RestoreSource::SnapshotRef(_) => "SnapshotRef",
            RestoreSource::FromPolicy(_) => "FromPolicy",
            RestoreSource::Identity(_) => "Identity",
        }
    }
}

/// The `fromPolicy` source: resolve a snapshot via a `SnapshotPolicy`'s identity, even when no `Snapshot` CR exists yet.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FromPolicy {
    /// Name of the `SnapshotPolicy` whose identity selects the snapshot.
    pub name: String,
    /// Namespace of the `SnapshotPolicy`; absent = the `Restore`'s own namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Restore the newest snapshot at or before this RFC3339 timestamp (point-in-time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    /// Which snapshot to pick: 0 = latest, 1 = previous, and so on.
    #[serde(default = "default_offset")]
    #[schemars(default = "default_offset")]
    pub offset: i64,
    /// The kopia source path to restore FROM, overriding the path kopiur derives
    /// from the policy.
    ///
    /// Normally the path is derived: a policy with one plain `pvc:`/`nfs` source
    /// contributes its own path, and a `pvcSelector` policy contributes the path
    /// its `sourcePathStrategy` would have produced for the PVC being restored
    /// (`/pvc/<name>` or `/pvc/<namespace>/<name>`) — the same rule the backup
    /// side used when it wrote the snapshot, so a fan-out restore fills each PVC
    /// from ITS OWN snapshot instead of the newest snapshot of any member.
    ///
    /// Set this when the derivation is ambiguous or wrong: selector sources that
    /// disagree on `sourcePathStrategy`/`sourcePathOverride` (kopiur fails closed
    /// rather than guess), a policy whose selector sources share one
    /// `sourcePathOverride`, or a cross-namespace `target.pvcRef` whose derived
    /// `/pvc/<namespace>/<name>` names a namespace the repository never saw.
    ///
    /// Write the path as the policy names it (`/pvc/<name>`), also when a kopia
    /// server records it inside a longer one (`snapshotIdentity: Login`).
    ///
    /// Mirrors `IdentitySource::source_path`: it selects which kopia source to
    /// READ, it does not change where the data is written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 4096))]
    pub source_path: Option<String>,
}

/// serde/schemars `default` for [`FromPolicy::offset`] — `0`, the latest snapshot
/// (ADR-0005 §1). A named fn so it backs BOTH `#[serde(default = ...)]` and
/// `#[schemars(default = ...)]`, which is what makes schemars 1 emit the OpenAPI
/// `default:` in the generated CRD schema.
fn default_offset() -> i64 {
    0
}

/// The `identity` source: a raw kopia `username@hostname:path` identity, exactly as
/// `kopia snapshot list` shows it; requires `spec.repository`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IdentitySource {
    /// The kopia `username` to match.
    pub username: String,
    /// The kopia `hostname` to match.
    pub hostname: String,
    /// The kopia source path to match; absent matches any path for the identity.
    /// Required, with the full recorded path, when the repository is behind a kopia
    /// server with `snapshotIdentity: Login`: there every policy has the same
    /// `username@hostname`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    /// Pin an exact kopia snapshot by ID.
    #[serde(
        default,
        rename = "snapshotID",
        skip_serializing_if = "Option::is_none"
    )]
    pub snapshot_id: Option<String>,
    /// Restore the newest snapshot at or before this RFC3339 timestamp (point-in-time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    /// Which snapshot to pick: 0 = latest, 1 = previous, and so on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<i64>,
}
