//! Kopia identity sub-objects: explicit overrides, repository defaults, the resolved pin.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Identity overrides — what kopia records as `username@hostname:path`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    /// Override the `username` portion of `username@hostname:path`; absent uses the resolved default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Override the `hostname` portion of `username@hostname:path`; absent uses the resolved default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
}

/// CEL expressions evaluated at admission to derive consumer identity when a
/// `SnapshotPolicy` doesn't override. Shared by `Repository` and
/// `ClusterRepository` (M5 gave the namespaced kind the same surface the
/// cluster-scoped kind has had since M1) — both mean the same thing: this
/// repository's backend is (or may be) shared, so its consumers need a
/// hostname/username recipe beyond the bare per-namespace default.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IdentityDefaults {
    /// This cluster's identity suffix for repositories shared across clusters
    /// (an RFC 1123 label, at most 32 characters; dots are rejected — the first
    /// `.` in a hostname is the namespace/cluster delimiter). When set, the
    /// default kopia identity hostname becomes `<namespace>.<cluster>` instead
    /// of `<namespace>`, so two clusters backing up same-named namespaces write
    /// distinct identities (and one cluster's retention prune can no longer
    /// touch the other's snapshots). Also exposed to `hostnameExpr`/
    /// `usernameExpr` as the CEL variable `cluster`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<String>,
    /// CEL expression for the kopia identity hostname (e.g. `"namespace"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname_expr: Option<String>,
    /// CEL expression for the kopia identity username (e.g. `"namespace + '-' + policyName"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username_expr: Option<String>,
}

/// A resolved kopia identity in status. On a `Snapshot` or `Restore` it is the name
/// kopia recorded. On a `SnapshotPolicy` it is the name the policy goes by, resolved
/// again on every reconcile; kopia records the same one, except through a kopia
/// server with `snapshotIdentity: Login`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedIdentity {
    /// The `username` part of `username@hostname:path`.
    pub username: String,
    /// The `hostname` part of `username@hostname:path`.
    pub hostname: String,
    /// The source path, when applicable (`username@hostname:path`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
}
