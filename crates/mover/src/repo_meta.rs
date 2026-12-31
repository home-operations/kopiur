//! Pure `kopiur_api::Backend` → mover-shape projections.
//!
//! Each helper here is a side-effect-free mapping from the CRD backend surface
//! to something a mover run (or the Job builder in [`crate::jobs`]) consumes:
//! the filesystem repo path/volume, the TLS CA-bundle ConfigMap, and the
//! serializable [`RepositoryConnect`] wire type. They live in the mover crate —
//! next to the work-spec contract — so non-controller callers (the
//! `kubectl kopiur` plugin's browse-session spawner) can build mover runs
//! without a controller dependency. The controller re-exports them unchanged.
//!
//! Every mapping is exhaustive over [`Backend`] (ADR §5.5): a new backend
//! variant cannot compile until each projection decides what it yields.

use kopiur_api::RouteError;
use kopiur_api::backend::{Backend, BackendRef, DirectBackend, RepoVolume};
use kopiur_api::common::RepositoryMode;
use kopiur_api::repository::ServerAccess;

use crate::error::CaBundleError;
use crate::jobs::{MountSource, VolumeMountSpec};
use crate::workspec::{DirectConnect, RepositoryAccess, RepositoryConnect, ServerConnectSpec};

/// The filesystem repo path for a `Filesystem` backend, or `None` for object
/// stores. Used to decide whether to mount a repo PVC and run kopia in-process.
pub fn filesystem_repo_path(backend: &Backend) -> Option<String> {
    backend.filesystem().map(|f| f.path.clone())
}

/// The repo volume source for a `Filesystem` backend, if any — a PVC or an inline
/// NFS export the mover mounts at [`filesystem_repo_path`]. `None` for object
/// stores and for a bare-path filesystem repo (a `hostPath`/baked-in mount).
pub fn filesystem_repo_mount_source(backend: &Backend) -> Option<MountSource> {
    let volume = backend.filesystem()?.volume.as_ref()?;
    Some(match volume {
        RepoVolume::Pvc(p) => MountSource::Pvc {
            claim_name: p.name.clone(),
        },
        RepoVolume::Nfs(n) => MountSource::Nfs {
            server: n.server.clone(),
            path: n.path.clone(),
        },
    })
}

/// The repository volume a mover Job mounts for a `Filesystem` backend with a
/// PVC/NFS source — [`filesystem_repo_mount_source`] mounted at
/// [`filesystem_repo_path`] — or `None` for object stores and bare-path repos.
///
/// THE one place a repository volume is built. Its `readOnly` is derived from
/// the `access` the mover CONNECTS that repository with
/// ([`RepositoryAccess::mounts_read_only`]), so the mount and the connect cannot
/// drift apart: a read-only mount under a read-write connect fails every read
/// once kopia auto-compacts the repository's manifests (the populator-fanout
/// flake; see [`RepositoryAccess`]). A site that writes passes
/// [`RepositoryAccess::ReadWrite`]; a read-only-capable site passes its op's
/// access (`Operation::repository_access`, `SnapshotReplicateOp::SOURCE_ACCESS`,
/// `SeedOpSpec::SOURCE_ACCESS`, `BrowseSessionOp::REPOSITORY_ACCESS`). There is
/// no `read_only` bool to set; a literal `RepositoryAccess::ReadOnly` argument
/// is still expressible, and the controller's
/// `repository_volumes_never_pass_a_literal_read_only_access` guard refuses it.
pub fn filesystem_repo_volume(
    backend: &Backend,
    access: RepositoryAccess,
) -> Option<VolumeMountSpec> {
    Some(VolumeMountSpec {
        source: filesystem_repo_mount_source(backend)?,
        mount_path: filesystem_repo_path(backend)?,
        read_only: access.mounts_read_only(),
    })
}

/// The TLS CA-bundle `ConfigMap` key reference an object-store backend declares,
/// if any: [`Backend::tls_ca_bundle_ref`] as a function. The controller's
/// `resolve_backend_ca` reads the referenced content at Job-build time;
/// [`backend_tls_ca_configmap`] projects just the name for the ConfigMap→repo
/// watch.
pub fn backend_tls_ca_keyref(backend: &Backend) -> Option<&kopiur_api::common::ConfigMapKeyRef> {
    backend.tls_ca_bundle_ref()
}

/// The TLS CA-bundle `ConfigMap` name an object-store backend references, if
/// any. Used by the ConfigMap→repo watch so editing a CA bundle re-triggers a
/// connect. Name-only projection of [`backend_tls_ca_keyref`].
pub fn backend_tls_ca_configmap(backend: &Backend) -> Option<&str> {
    backend_tls_ca_keyref(backend).and_then(|c| c.config_map_name.as_deref())
}

/// A repository behind a kopia server was given to something that can only open
/// storage directly: [`backend_to_direct_connect`], and the callers that cannot run
/// against a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "spec.backend.kopiaServer is not supported by this version of kopiur yet, so nothing runs \
     against this repository. Fix: use a repository on direct storage, or upgrade kopiur"
)]
pub struct KopiaServerUnsupported;

/// Why a backend cannot be turned into a work spec's `repository`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectError {
    /// The spec does not say how to reach the repository.
    #[error(transparent)]
    Route(#[from] RouteError),
    /// The content of a kopia server's CA bundle must not go into a work spec.
    #[error(transparent)]
    CaBundle(#[from] CaBundleError),
}

/// Pure `Backend -> RepositoryConnect` translation (no kube types), so it is
/// unit-testable and shared by every reconciler plus the browse-session spawner.
///
/// Exhaustive over every CRD `Backend` variant — a new backend cannot compile
/// until it is wired through to the mover. Credentials never appear here; they
/// flow to the mover Job as env vars from the referenced Secret (ADR §4.10).
///
/// `ca_bundle_pem` is the RESOLVED content of the CA bundle the backend refers to
/// (S3's `tls.caBundleRef`, a kopia server's `trust.caBundle`), or `None` when it
/// declares none. The parameter exists so that no caller can compile without
/// deciding where the CA comes from — the field was silently dropped for every
/// mover before it was added (issue behind PR #364). It is ignored for every other
/// backend.
///
/// `mode` is the repository's own `spec.mode`. A kopia server does not refuse
/// writes on a read-only connection, so its connect carries the mode for the mover
/// to do it. Direct storage does not need it: there kopia enforces the access the
/// operation connects with.
///
/// Fails when the server block holds a malformed value, or its CA bundle is missing or
/// holds anything but certificates.
pub fn backend_to_repository_connect(
    backend: &Backend,
    mode: RepositoryMode,
    ca_bundle_pem: Option<String>,
) -> Result<RepositoryConnect, ConnectError> {
    match backend.split() {
        BackendRef::Direct(direct) => {
            Ok(direct_to_repository_connect(&direct, ca_bundle_pem).into())
        }
        BackendRef::Server(server) => {
            let access = ServerAccess::parse(server).map_err(RouteError::from)?;
            Ok(ServerConnectSpec::new(&access, mode, ca_bundle_pem)?.into())
        }
    }
}

/// [`backend_to_repository_connect`] for work that needs the storage itself.
pub fn backend_to_direct_connect(
    backend: &Backend,
    ca_bundle_pem: Option<String>,
) -> Result<DirectConnect, KopiaServerUnsupported> {
    match backend.split() {
        BackendRef::Direct(direct) => Ok(direct_to_repository_connect(&direct, ca_bundle_pem)),
        BackendRef::Server(_) => Err(KopiaServerUnsupported),
    }
}

/// [`backend_to_repository_connect`] for a field that only accepts direct storage.
pub fn direct_to_repository_connect(
    backend: &DirectBackend,
    ca_bundle_pem: Option<String>,
) -> DirectConnect {
    match backend {
        DirectBackend::Filesystem(f) => DirectConnect::Filesystem {
            path: f.path.clone(),
        },
        DirectBackend::S3(s) => DirectConnect::S3 {
            bucket: s.bucket.clone(),
            endpoint: s.endpoint.clone(),
            prefix: s.prefix.clone(),
            region: s.region.clone(),
            disable_tls: s.tls.as_ref().map(|t| t.disable_tls).unwrap_or(false),
            disable_tls_verification: s
                .tls
                .as_ref()
                .map(|t| t.insecure_skip_verify)
                .unwrap_or(false),
            ca_bundle_pem,
            // Workload identity: no static keys in the env — kopia is invoked
            // with explicitly-empty key flags so its credential chain resolves
            // ambiently (IRSA / EKS Pod Identity / IMDS).
            ambient_credentials: s
                .auth
                .as_ref()
                .is_some_and(|a| a.workload_identity.is_some()),
        },
        DirectBackend::Azure(a) => DirectConnect::Azure {
            container: a.container.clone(),
            storage_account: a.storage_account.clone(),
            prefix: a.prefix.clone(),
        },
        DirectBackend::Gcs(g) => DirectConnect::Gcs {
            bucket: g.bucket.clone(),
            prefix: g.prefix.clone(),
        },
        DirectBackend::B2(b) => DirectConnect::B2 {
            bucket: b.bucket.clone(),
            prefix: b.prefix.clone(),
        },
        DirectBackend::Sftp(s) => DirectConnect::Sftp {
            host: s.host.clone(),
            path: s.path.clone(),
            port: s.port,
            username: s.username.clone(),
            keyfile: None,
        },
        DirectBackend::WebDav(w) => DirectConnect::WebDav { url: w.url.clone() },
        DirectBackend::Rclone(r) => DirectConnect::Rclone {
            remote_path: r.remote_path.clone(),
            startup_timeout: r.startup_timeout.clone(),
        },
        DirectBackend::Gdrive(g) => DirectConnect::Gdrive {
            folder_id: g.folder_id.clone(),
        },
    }
}

#[cfg(test)]
mod tests;
