//! Errors that keep a `Snapshot` from being deleted, and the way out they have to name.

use crate::consts::{SKIP_SNAPSHOT_CLEANUP_ANNOTATION, SNAPSHOT_CLEANUP_FINALIZER};
use crate::error::Error;

/// Append the deletion-path escape hatch to a credentials error message.
///
/// `resolve_mover_creds`'s messages are shared by every mover, so they cannot name a
/// remedy that exists only for a `Snapshot`'s finalizer. Here they can — and must: on
/// this path a credential error does not merely fail a run, it blocks the CR from being
/// deleted at all, and the user is owed the way out (#255).
///
/// This covers the residue the pin deliberately does not: `credentialProjection.allowed`
/// is resolved from the LIVE repository, so an owner who revokes it — or deletes the
/// `ClusterRepository` outright — still denies projection, correctly. Honoring a revoked
/// consent on the strength of a stale pin would be worse than a stuck finalizer; naming
/// the escape hatch is the right answer instead.
pub(super) fn stuck_finalizer_hint(msg: &str, namespace: &str, name: &str) -> String {
    format!(
        "{msg} Until then, Snapshot `{namespace}/{name}` stays terminating (finalizer \
         `{SNAPSHOT_CLEANUP_FINALIZER}`). To remove it without deleting the kopia snapshot, \
         annotate the Snapshot `{SKIP_SNAPSHOT_CLEANUP_ANNOTATION}: \"true\"`."
    )
}

/// Enrich a deletion-path blocker with the stuck-finalizer escape hatch
/// ([`stuck_finalizer_hint`]), preserving the error's variant (and therefore
/// its retry class).
///
/// Two dependency shapes can be deleted out from under a terminating
/// `Snapshot` and silently wedge its finalizer: the credential Secret
/// ([`Error::MissingDependency`], #255) and the CA ConfigMap
/// ([`Error::MissingCaBundle`]), which namespace teardown reaps just like the
/// Secret. And a repository nobody can use as it is stored wedges it until
/// somebody edits that one. All of these must carry the way out. The rest is
/// either retried and over soon, or says nothing about this Snapshot, and passes
/// through untouched. Exhaustive, so a new error has to decide.
pub(crate) fn hint_deletion_blocker(e: Error, namespace: &str, name: &str) -> Error {
    match e {
        Error::MissingDependency(m) => {
            Error::MissingDependency(stuck_finalizer_hint(&m, namespace, name))
        }
        Error::MissingCaBundle(m) => {
            Error::MissingCaBundle(stuck_finalizer_hint(&m, namespace, name))
        }
        e @ (Error::Route(_) | Error::RepositoryParked(_) | Error::ServerRepositoryRefused(_)) => {
            Error::SnapshotCleanupBlocked {
                hint: stuck_finalizer_hint(&format!("{e}."), namespace, name),
                source: Box::new(e),
            }
        }
        e @ (Error::SnapshotCleanupBlocked { .. }
        | Error::Kube(_)
        | Error::Kopia(_)
        | Error::Validation(_)
        | Error::BlockedOnGrant(_)
        | Error::MissingRecordedIdentity(_)
        | Error::MissingSourcePvc(_)
        | Error::InheritSourceMissing(_)
        | Error::Serialization(_)
        | Error::BuildJob(_)
        | Error::CatalogExpiryIncomplete { .. }
        | Error::ChildRejected { .. }
        | Error::InvalidSchedule(_)
        | Error::Invariant(_)
        | Error::WebhookSetup(_)
        | Error::WebhookCert(_)) => e,
    }
}
