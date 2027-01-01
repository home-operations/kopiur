//! Kopia identity failures: `identityDefaults` CEL, identity component/path
//! shape, cross-policy collisions, and the identity-fork guards.

use super::describe::describe_identity_change_consumers;
use thiserror::Error;

/// A kopia identity failure (CEL templating, shape, collision, fork guard).
/// Wrapped by [`ValidationError::Identity`](super::ValidationError::Identity).
#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum IdentityError {
    /// A `Repository`/`ClusterRepository` `identityDefaults` CEL expression
    /// (`hostnameExpr` / `usernameExpr`) failed to **compile** (a syntax error, or
    /// it exceeds the length budget). Surfaced at admission so a bad expression
    /// never reaches status (ADR-0004 §5).
    #[error("identity CEL expression {expr:?} failed to compile: {reason} (check the CEL syntax)")]
    IdentityExprCompile {
        /// The offending CEL expression.
        expr: String,
        /// The parser's reason (or the length-budget message).
        reason: String,
    },

    /// A `Repository`/`ClusterRepository` `identityDefaults` CEL expression
    /// referenced a variable outside its environment (e.g. a typo), or otherwise
    /// failed to evaluate at admission (ADR-0004 §5). The environment is
    /// `namespace`, `policyName`, `labels`, `annotations`, `cluster`.
    #[error(
        "identity CEL expression {expr:?} failed to evaluate: {reason} \
         (available variables: namespace, policyName, labels, annotations, cluster)"
    )]
    IdentityExprEval {
        /// The offending CEL expression.
        expr: String,
        /// The evaluation error (e.g. an undeclared-variable reference).
        reason: String,
    },

    /// A `Repository`/`ClusterRepository` `identityDefaults` CEL expression
    /// evaluated to a non-string value. `hostnameExpr`/`usernameExpr` must return
    /// a string (ADR-0004 §5).
    #[error("identity CEL expression {expr:?} must return a string, got {got}")]
    IdentityExprType {
        /// The offending CEL expression.
        expr: String,
        /// The CEL value type it returned instead of a string.
        got: String,
    },

    /// A `SnapshotPolicy`'s resolved kopia identity (`username@hostname[:path]`)
    /// collides with an already-admitted `SnapshotPolicy`'s identity in the **same**
    /// repository. Two recipes interleaving snapshots into one kopia identity corrupts
    /// the snapshot history, so the webhook rejects the second one (ADR-0005 §6).
    #[error(
        "resolved identity {identity:?} is already used by SnapshotPolicy {conflict:?} in \
         repository {repo}; two policies cannot share a kopia identity. Fix: set a distinct \
         spec.identity, or use a different repository"
    )]
    IdentityCollision {
        /// The resolved `username@hostname[:path]` identity that collided.
        identity: String,
        /// `namespace/name` of the already-admitted conflicting `SnapshotPolicy`.
        conflict: String,
        /// Normalized key (`Kind[/namespace]/name`) of the repository BOTH
        /// policies resolve that identity in — for a multi-repository policy
        /// this names WHICH member pair collided (the other members may be
        /// perfectly fine).
        repo: String,
    },

    /// A kopia identity component (`username` or `hostname`) — whether an explicit
    /// `spec.identity` override or the value an `identityDefaults` CEL expression
    /// resolved to — contains a character that breaks kopia's
    /// `username@hostname:path` contract. kopia parses a source on the **first** `@`
    /// and **first** `:` with no escaping, so an embedded `@`, `:`, ASCII whitespace,
    /// or control character silently misparses the identity into a *different* one
    /// (or makes the snapshot un-findable on `snapshot list --source`). Rejected at
    /// admission/resolution so it never reaches a mover Job. Shape-only — every other
    /// character (dots, dashes, slashes, unicode letters) is allowed.
    #[error("{field} {value:?} is not a valid kopia identity component: {reason}")]
    IdentityComponentInvalid {
        /// The offending field (e.g. `"spec.identity.username"` or `"resolved hostname"`).
        field: String,
        /// The rejected value.
        value: String,
        /// What's wrong (e.g. `"must not contain ':'"`).
        reason: String,
    },

    /// A kopia identity `sourcePath` is malformed — empty, or it contains a newline
    /// or an ASCII control character. The path is everything after the first `:` in
    /// `username@hostname:path`; it may legitimately contain spaces and further `:`,
    /// but not control characters, and must be non-empty when set.
    #[error("{field} {value:?} is not a valid kopia source path: {reason}")]
    IdentitySourcePathInvalid {
        /// The offending field (e.g. `"spec.sources[0].sourcePathOverride"`).
        field: String,
        /// The rejected value.
        value: String,
        /// What's wrong and how to fix it.
        reason: String,
    },

    /// A `Repository`/`ClusterRepository` `identityDefaults.cluster` is not a
    /// valid RFC 1123 label, or contains a `.`. `cluster` is appended onto the namespace as
    /// `<namespace>.<cluster>` for the default hostname, and
    /// [`crate::identity::classify_hostname`] splits that hostname back apart at
    /// the FIRST `.` — a `cluster` value with an embedded dot would just shift
    /// which suffix classifies as "own cluster" rather than error, so the value is
    /// rejected outright at admission instead of letting classification silently
    /// disagree with intent.
    #[error("identityDefaults.cluster {value:?} is not a valid cluster identity suffix: {reason}")]
    ClusterNameInvalid {
        /// The rejected cluster name.
        value: String,
        /// What's wrong and how to fix it (e.g. the RFC 1123 shape, or the dot-as-delimiter rule).
        reason: String,
    },

    /// An UPDATE to a `SnapshotPolicy` would change its resolved kopia identity
    /// (`username@hostname`, or a source's path) while the policy already has snapshot
    /// history. New snapshots would land under the new kopia source: Kopiur's own GFS
    /// retention pools ALL of a policy's `Snapshot` CRs regardless of identity, so the
    /// old and new lineages don't get independent retention — they compete for the same
    /// `keepLatest`/`keepDaily`/etc. buckets in one merged timeline, and restore/verify/
    /// `fromPolicy` resolve only the new identity (the old lineage stays reachable via
    /// `Restore.source.identity`). Rejected unless the change is acknowledged with the
    /// `kopiur.home-operations.com/allow-identity-change` annotation
    /// ([`crate::consts::ALLOW_IDENTITY_CHANGE_ANNOTATION`]).
    #[error(
        "this edit changes the policy's kopia identity ({old:?} → {new:?}) but it already has \
         snapshots — new snapshots start a separate history that shares retention with the old \
         one, and restore/verify only see the new identity. Fix: add annotation \
         kopiur.home-operations.com/allow-identity-change (any non-empty value)"
    )]
    IdentityWouldFork {
        /// The previously-pinned identity (or source path).
        old: String,
        /// The new identity (or source path) this edit would resolve to.
        new: String,
    },

    /// The multi-repository analogue of [`Self::IdentityWouldFork`]: an UPDATE
    /// to a `SnapshotPolicy` would change the kopia identity it resolves to
    /// **in one of its member repositories** (each member resolves its own
    /// identity under that repository's `identityDefaults`) while the policy
    /// already has snapshot history. The message names WHICH repository's
    /// lineage would fork — with N members, the other N-1 may be unaffected.
    /// Same acknowledgement release as the single-repo variant.
    #[error(
        "this edit changes the policy's kopia identity in repository {repo} ({old:?} → {new:?}) \
         but it already has snapshots — new snapshots start a separate history that shares \
         retention with the old one, and restore/verify only see the new identity. Fix: add \
         annotation kopiur.home-operations.com/allow-identity-change (any non-empty value)"
    )]
    IdentityWouldForkInRepository {
        /// Normalized key (`Kind[/namespace]/name`) of the member repository
        /// whose lineage this edit would fork.
        repo: String,
        /// The previously-resolved `username@hostname` in that repository.
        old: String,
        /// The `username@hostname` this edit would resolve to in that repository.
        new: String,
    },

    /// An UPDATE to a `SnapshotPolicy` with snapshot history changes an input its
    /// kopia identity could be rendered from — its labels, annotations, or
    /// `spec.identity` — while a referenced repository does not exist yet (issue
    /// #677 admits references to absent repositories). Labels and annotations
    /// only reach the identity through that repository's `identityDefaults` CEL,
    /// which cannot be read while it is absent, so the edit cannot be shown to
    /// preserve the identity. Admitting it would let the controller silently
    /// re-identify the policy once the repository appears; instead it is
    /// rejected until the repository exists, or acknowledged with the same
    /// `allow-identity-change` annotation as [`Self::IdentityWouldFork`].
    #[error(
        "this edit changes the labels, annotations or spec.identity of a policy that already has \
         snapshots (identity {old:?}), but repository {repo} does not exist yet, so whether its \
         identityDefaults would give the policy a new kopia identity — starting a separate \
         history — cannot be checked. Fix: create repository {repo} first and re-apply this \
         edit, or add annotation kopiur.home-operations.com/allow-identity-change (any non-empty \
         value) if a new identity is intended"
    )]
    IdentityForkUncheckable {
        /// Normalized key (`Kind[/namespace]/name`) of the absent repository.
        repo: String,
        /// The previously-pinned `username@hostname` in that repository.
        old: String,
    },

    /// An UPDATE to a `Repository`/`ClusterRepository`'s `identityDefaults`
    /// (`cluster`, `hostnameExpr`, or `usernameExpr`) would silently re-identify
    /// every consumer `SnapshotPolicy` that resolves through those defaults —
    /// identity is re-resolved from the LIVE repository on every reconcile/backup
    /// (nothing about a *repository's* defaults is pinned the way a policy's own
    /// `spec.identity` is), so this edit changes what each affected policy
    /// resolves to on its very next backup with **no per-policy edit** to
    /// acknowledge it. Exactly like [`Self::IdentityWouldFork`], new snapshots
    /// would land under a new kopia lineage while the old lineage's `Snapshot`
    /// CRs keep competing with it in the same merged GFS retention timeline
    /// (Kopiur pools a policy's CRs regardless of identity, so nothing is
    /// independently retained) — but here it happens fleet-wide in one apply.
    /// Rejected unless the repository carries the
    /// `kopiur.home-operations.com/allow-identity-change` annotation
    /// ([`crate::consts::ALLOW_IDENTITY_CHANGE_ANNOTATION`]).
    #[error(
        "this identityDefaults edit would change the kopia identity of {} — their new snapshots \
         start a separate history, and restore/verify only see the new identity. Fix: add \
         annotation kopiur.home-operations.com/allow-identity-change (any non-empty value), or \
         first set an explicit spec.identity (username and hostname) on those policies",
        describe_identity_change_consumers(consumers)
    )]
    RepositoryIdentityWouldFork {
        /// `namespace/name` of every consumer `SnapshotPolicy` with existing
        /// snapshot history that this edit would re-identify (the message
        /// truncates the rendered list to 5 names; this field carries all of
        /// them).
        consumers: Vec<String>,
    },

    /// An UPDATE to a repository behind a kopia server changes `snapshotIdentity`,
    /// or the `login` while `snapshotIdentity` is `Login`. Every policy of the
    /// repository is then recorded under a new name, whether or not it sets
    /// `spec.identity`, with the same consequences as
    /// [`Self::RepositoryIdentityWouldFork`] and the same acknowledgement.
    #[error(
        "this edit to spec.backend.kopiaServer (snapshotIdentity or login) would change the name \
         kopia records snapshots under for {} — their new snapshots start a separate history, \
         and restore/verify only see the new one. Fix: undo the change, or add annotation \
         kopiur.home-operations.com/allow-identity-change (any non-empty value)",
        describe_identity_change_consumers(consumers)
    )]
    RecordedNamesWouldChange {
        /// `namespace/name` of every consumer `SnapshotPolicy` with snapshot
        /// history (the message shows at most 5).
        consumers: Vec<String>,
    },

    /// An UPDATE replaces a policy's repository with one that records the policy
    /// under another name (from or to a kopia server with `snapshotIdentity: Login`,
    /// or between two logins), while the policy has snapshot history. The policy's
    /// own identity is unchanged, but its recorded history is not continued. Same
    /// acknowledgement as [`Self::IdentityWouldFork`].
    #[error(
        "this edit moves the policy from repository {old} to {new}, which records its snapshots \
         under another kopia name (snapshotIdentity or login differ), and the policy already has \
         snapshots — new snapshots start a separate history that shares retention with the old \
         one, and restore/verify only see the new one. Fix: add annotation \
         kopiur.home-operations.com/allow-identity-change (any non-empty value)"
    )]
    RecordedNamesDifferBetweenRepositories {
        /// Normalized key (`Kind[/namespace]/name`) of the replaced repository.
        old: String,
        /// Normalized key of the repository replacing it.
        new: String,
    },

    /// A policy resolves to no source path, and its repository is behind a kopia
    /// server. Without a path kopia would look at every path of the user, which
    /// can be another policy's.
    #[error(
        "policy identity {identity:?} has no source path, so its snapshots cannot be told apart \
         on a kopia server. Fix: give the SnapshotPolicy a source in spec.sources"
    )]
    PolicySourcePathMissing {
        /// The policy's `username@hostname`.
        identity: String,
    },

    /// A `Restore` names a recorded `username@hostname` without a path, on a
    /// repository that records every policy under that one name.
    #[error(
        "spec.source.identity {identity:?} has no sourcePath, but this repository records every \
         policy under its login (snapshotIdentity: Login), so the newest snapshot of any policy \
         would match. Fix: set spec.source.identity.sourcePath to the full path `kopia snapshot \
         list --all --json` shows, or use spec.source.fromPolicy"
    )]
    RecordedPathMissing {
        /// The `username@hostname` that was asked for.
        identity: String,
    },
}
