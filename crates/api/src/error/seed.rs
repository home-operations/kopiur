//! Repository `spec.seed` failures: mountability, mode/format conflicts,
//! self-seeding, and seed-source Secret placement.

use thiserror::Error;

/// A repository `spec.seed` failure. Wrapped by
/// [`ValidationError::Seed`](super::ValidationError::Seed).
#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum SeedError {
    /// `spec.seed` on a repository whose own backend is a **bare-path**
    /// filesystem (`filesystem` with no `volume`). Seeding runs in a mover Job;
    /// a bare path is the one backend the CONTROLLER connects to in-process,
    /// and the Job would have nothing mounted at it (issue #380).
    #[error(
        "spec.seed needs a backend the seeding Job can mount, but backend.filesystem is a bare \
         path {path:?} with no `volume`. Fix: set backend.filesystem.volume (a PVC or NFS \
         export), or use an object-store backend"
    )]
    SeedRequiresMountableRepository {
        /// The bare in-pod path the repository declares.
        path: String,
    },

    /// `spec.seed.from.backend` is itself a **bare-path** filesystem backend.
    /// Same mover-topology problem as [`Self::SeedRequiresMountableRepository`],
    /// one field over: nothing would be mounted at the source path either.
    #[error(
        "spec.seed.from.backend is a filesystem backend with no `volume` ({path:?}), so the \
         seeding Job cannot mount it. Fix: give it a `volume` (the PVC or NFS export holding \
         the mirror), or use an object-store backend"
    )]
    SeedSourceRequiresMountableBackend {
        /// The bare in-pod path the seed source declares.
        path: String,
    },

    /// `spec.seed` on a `mode: ReadOnly` repository. Seeding is the largest
    /// write a repository ever takes, so the two are contradictory.
    #[error(
        "spec.seed cannot write to a repository with spec.mode: ReadOnly. Fix: seed with mode: \
         ReadWrite and switch to ReadOnly once status.seed is set, or remove spec.seed"
    )]
    SeedOnReadOnlyRepository,

    /// A blob-mode seed (`seed.from.backend`) alongside explicit
    /// `spec.create.{splitter,hash,encryption,ecc}`. `kopia repository sync-to`
    /// copies the mirror's repository-format blob verbatim, so the declared
    /// algorithms are never applied — kopiur does not accept inert fields.
    #[error(
        "spec.create sets {}, but a blob-mode seed (from.backend) copies the mirror's format \
         as-is, so they are ignored. Fix: remove them, or seed with spec.seed.from.repository, \
         which uses the format you declare",
        fields.join(", ")
    )]
    SeedCreateOptionsInert {
        /// The `create.*` field paths that would be ignored, e.g.
        /// `["create.splitter", "create.hash"]`.
        fields: Vec<String>,
    },

    /// A mode-specific `spec.seed` tuning block paired with the other mode's
    /// source (`seed.sync` with `from.repository`, `seed.migrate` or
    /// `seed.credentialProjection.enabled` with `from.backend`). Honoring it
    /// silently would make it an inert field.
    #[error(
        "spec.seed.{field} only applies when spec.seed.from sets `{expected_source}`, but this \
         seed uses `{actual_source}`. Fix: remove spec.seed.{field}, or use a \
         `{expected_source}` source"
    )]
    SeedTuningNotApplicable {
        /// The offending `spec.seed` sub-field (e.g. `sync`, `migrate`).
        field: String,
        /// The `spec.seed.from` variant key the field belongs to.
        expected_source: String,
        /// The `spec.seed.from` variant key actually set.
        actual_source: String,
    },

    /// `spec.seed.from.backend` resolves to the same storage target as the
    /// repository's own `spec.backend` (same `backend_target_key`) — the seed
    /// would read and write one location.
    #[error(
        "spec.seed.from.backend is the same {backend} storage as this repository's \
         spec.backend; a repository cannot be seeded from itself. Fix: point \
         spec.seed.from.backend at the off-site mirror's storage"
    )]
    SeedSourceSameAsRepository {
        /// The backend kind both sides resolved to.
        backend: String,
    },

    /// The repository's filesystem backend and its filesystem seed source share
    /// one in-pod `path`, so the seeding mover Job would carry two volumeMounts
    /// at a single `mountPath` — an invalid pod spec.
    #[error(
        "this repository's filesystem backend and spec.seed.from.backend both mount at {path:?} \
         in the seeding pod. Fix: give the seed source a different backend.path (e.g. \
         /seed-source); this only changes the mount point, not where the data lives"
    )]
    SeedMountPathCollision {
        /// The shared in-pod mount path.
        path: String,
    },

    /// `spec.seed.from.repository` points at the repository being defined.
    #[error(
        "spec.seed.from.repository points at this same {kind} {name:?}; a repository cannot be \
         seeded from itself. Fix: point it at the surviving replica (typically the off-site \
         one)"
    )]
    SeedSourceSelfReference {
        /// The repository kind both sides name.
        kind: String,
        /// The repository name both sides name.
        name: String,
    },

    /// A `ClusterRepository`'s `spec.seed.from.backend` credential Secret pins a
    /// namespace. A cluster-scoped repository's movers resolve their Secrets in
    /// the namespace the bootstrap Job runs in — the operator's own namespace
    /// unless `encryption.passwordSecretRef.namespace` pins another — which the
    /// spec cannot name here, so a pinned namespace is a dead reference.
    #[error(
        "spec.seed.from.backend auth.secretRef {secret:?} sets namespace {namespace:?}, but a \
         ClusterRepository's seeding Job reads Secrets from the operator's namespace (or \
         encryption.passwordSecretRef.namespace). Fix: omit `namespace` and put the Secret next \
         to encryption.passwordSecretRef"
    )]
    SeedSourceSecretNamespaceForbidden {
        /// The referenced Secret name.
        secret: String,
        /// The forbidden namespace it pinned.
        namespace: String,
    },

    /// A namespaced `Repository`'s `spec.seed.from.backend` credential Secret is
    /// pinned to some OTHER namespace. The seeding Job runs in the repository's
    /// namespace and loads the Secret via `envFrom`, which is namespace-local.
    #[error(
        "spec.seed.from.backend auth.secretRef {secret:?} is in namespace {namespace:?}, but \
         the seeding Job runs in {repository_namespace:?} and can only read Secrets there. Fix: \
         put the Secret in {repository_namespace:?}"
    )]
    SeedSourceSecretNamespaceMismatch {
        /// The referenced Secret name.
        secret: String,
        /// The namespace it was pinned to.
        namespace: String,
        /// The repository's own namespace, where the seeding Job runs.
        repository_namespace: String,
    },
}
