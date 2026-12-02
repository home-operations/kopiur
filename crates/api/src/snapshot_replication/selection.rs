//! Pure accessors over a [`SnapshotReplicationSpec`] that the admission webhook
//! and the controller both evaluate, so the identity-overlap check reads the
//! spec the same way on both sides.

use super::{IdentityMatcher, Pruning, SnapshotReplicationSpec};

impl SnapshotReplicationSpec {
    /// The `spec.selection.identities` include/exclude matchers, or empty slices
    /// when no selection is set (absent selection = every identity, which is
    /// exactly what empty `include`/`exclude` lists mean to the shared matcher).
    pub fn selection_matchers(&self) -> (&[IdentityMatcher], &[IdentityMatcher]) {
        match self.selection.as_ref().and_then(|s| s.identities.as_ref()) {
            Some(ids) => (&ids.include, &ids.exclude),
            None => (&[], &[]),
        }
    }

    /// Whether `spec.pruning` is `mirrorSource` — the mode that turns an identity
    /// overlap into data loss. Exhaustive over [`Pruning`] so a new mode must
    /// decide its overlap rule here.
    pub fn mirrors_source(&self) -> bool {
        match self.pruning.as_ref() {
            Some(Pruning::MirrorSource(_)) => true,
            Some(Pruning::None(_) | Pruning::Retention(_)) | None => false,
        }
    }
}
