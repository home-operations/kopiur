//! The `SnapshotPolicy` front door to [`resolve_identity`]: the one place a
//! policy's spec + metadata become an [`IdentityInputs`].

use std::collections::BTreeMap;

use super::{IdentityInputs, resolve_identity};
use crate::common::{IdentityDefaults, ResolvedIdentity};
use crate::error::ValidationResult;
use crate::snapshot_policy::SnapshotPolicySpec;

/// Resolve a `SnapshotPolicy`'s kopia identity from its `name`/`namespace`,
/// spec (`spec.identity` overrides), metadata maps (the CEL `labels` /
/// `annotations`), the referenced repository's `identityDefaults`, and a kopia
/// `source_path` the CALLER already derived (normally through
/// [`crate::expand::identity_source_path`]).
///
/// **Pure, and deliberately NO fallback.** `source_path` is recorded verbatim
/// and a pathless resolution stays pathless. The callers do not agree on what a
/// pathless policy means, and each such answer is a kopia identity key that
/// existing history was recorded under, so each caller writes its own rule
/// visibly at the call site:
///
/// - the backup mover identity (controller `snapshot::build`) records a
///   pathless resolution under `/data`;
/// - the restore lookup (`config_identity_for_path`) uses `/data` only when the
///   policy has sources;
/// - `config_identity`, the `status.resolved.identity` mirror and the admission
///   collision guard keep it pathless (the webhook also maps a path-derivation
///   error to a pathless identity rather than skipping the check).
pub fn resolve_policy_identity(
    name: &str,
    namespace: &str,
    spec: &SnapshotPolicySpec,
    labels: Option<&BTreeMap<String, String>>,
    annotations: Option<&BTreeMap<String, String>>,
    defaults: Option<&IdentityDefaults>,
    source_path: Option<&str>,
) -> ValidationResult<ResolvedIdentity> {
    resolve_identity(&IdentityInputs {
        object_name: name,
        namespace,
        overrides: spec.identity.as_ref(),
        defaults,
        labels,
        annotations,
        source_path,
    })
}
