//! Rules for a repository reached through a kopia server
//! (`spec.backend.kopiaServer`), and for the objects that refer to one.
//!
//! Each rule is written once here and called by both the webhook and the
//! reconcilers. A repository on direct storage passes all of them untouched,
//! apart from [`RouteError::MissingEncryption`], which the CRD schema enforced
//! while `spec.encryption` was a required field.

use std::collections::BTreeMap;

use super::spec::RepoSpecView;
use crate::backend::{Backend, BackendRef, ServerUrl, SnapshotIdentityMode};
use crate::common::{RepositoryKind, RepositoryRef};
use crate::consts::{ALLOW_SERVER_URL_CHANGE_ANNOTATION, DEFAULT_INDEX_BLOB_WARN_THRESHOLD};
use crate::error::{
    RouteError, ServerAccessError, StorageOnlyConsumer, StorageOnlyField, ValidationError,
    ValidationResult,
};
use crate::repository::{
    AnyRepository, ObservedRepositoryId, RepositoryHealthSpec, RepositoryRoute,
};
use crate::snapshot_policy::SnapshotPolicySpec;
use crate::validate::validate_backend;

/// Everything that decides how a repository is reached: a readable server block, the
/// credentials that belong to it, no field the connection cannot honor, and a
/// `status.uniqueId` of the same kind.
///
/// A reconciler must not act on a repository that fails this: not create it, not
/// remove its `Maintenance`, and not release a finalizer. The spec half is also
/// part of [`validate_repository`](super::validate_repository) and
/// [`validate_cluster_repository`](super::validate_cluster_repository).
pub fn validate_repository_access(repo: AnyRepository<'_>) -> Vec<ValidationError> {
    let view = match repo {
        AnyRepository::Namespaced(r) => RepoSpecView::from(&r.spec),
        AnyRepository::Cluster(r) => RepoSpecView::from(&r.spec),
    };
    let mut errs = Vec::new();
    // Direct storage settings are left to the aggregates: the `Repository`
    // reconciler has never re-checked them, so stored objects may break a rule.
    if view.backend.kopia_server().is_some() {
        errs.extend(validate_backend(view.backend).err());
    }
    errs.extend(access_errors(&view));
    errs.extend(validate_repository_pin(repo).err());
    errs
}

/// Why nothing may be started against a repository until somebody edits it, or until it
/// has connected ([`validate_repository_use`]).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RepositoryUnusable {
    /// Its spec does not say how to reach it.
    #[error(transparent)]
    Route(#[from] RouteError),
    /// It does, but the object may not be used like this.
    #[error(transparent)]
    Refused(#[from] ValidationError),
}

/// How to reach `repo`, for everybody who is about to use it: a mover, a browse session,
/// `kubectl kopiur browse --local`. All of them send a password there, so all of them ask
/// here first, whatever phase the repository reports.
///
/// The repository's own reconciler asks [`validate_repository_access`] instead: it has to
/// make the first connect to a new URL, which this waits for.
pub fn validate_repository_use(
    repo: AnyRepository<'_>,
) -> Result<RepositoryRoute, RepositoryUnusable> {
    let route = repo.route()?;
    let refused = validate_repository_access(repo).into_iter().next();
    match refused.or_else(|| validate_server_connected(repo).err()) {
        Some(e) => Err(e.into()),
        None => Ok(route),
    }
}

/// The spec rules that depend on how the backend is reached.
pub(super) fn access_errors(view: &RepoSpecView<'_>) -> Vec<ValidationError> {
    match view.backend.split() {
        BackendRef::Direct(direct) => match view.encryption {
            Some(_) => Vec::new(),
            None => vec![
                RouteError::MissingEncryption {
                    backend: direct.kind_str(),
                }
                .into(),
            ],
        },
        BackendRef::Server(_) => StorageOnlyField::ALL
            .into_iter()
            .filter(|field| is_set(view, *field))
            .map(|field| ServerAccessError::FieldNeedsStorage { field }.into())
            .collect(),
    }
}

/// Whether the spec asks for `field`. A value that means "off" does not.
fn is_set(view: &RepoSpecView<'_>, field: StorageOnlyField) -> bool {
    match field {
        StorageOnlyField::Encryption => view.encryption.is_some(),
        StorageOnlyField::Create => view.create.is_some(),
        StorageOnlyField::Seed => view.seed.is_some(),
        StorageOnlyField::Parameters => view.parameters.is_some(),
        StorageOnlyField::Maintenance => view.maintenance.is_some_and(|m| m.enabled),
        StorageOnlyField::Throttle => view.mover_defaults.is_some_and(|m| m.throttle.is_some()),
        StorageOnlyField::IndexBlobWarnThreshold => asks_for_index_blob_warning(view.health),
        StorageOnlyField::Server => view.hosts_server,
    }
}

/// `0` turns the warning off. The schema default is let through too: the API
/// server fills it in whenever `spec.health` is present, so a user who only set
/// `health.probe` would otherwise be told to remove a field they never wrote.
fn asks_for_index_blob_warning(health: Option<&RepositoryHealthSpec>) -> bool {
    health
        .and_then(|h| h.index_blob_warn_threshold)
        .is_some_and(|n| n != 0 && n != DEFAULT_INDEX_BLOB_WARN_THRESHOLD)
}

/// `status.uniqueId` must name what `spec.backend` reaches: the same kind, and for a
/// kopia server the same URL, unless the
/// [`ALLOW_SERVER_URL_CHANGE_ANNOTATION`] names the new one. Which storage a direct
/// pin names is not compared here.
///
/// Admission runs [`validate_server_url_change`] on the edit itself. This is the same
/// rule for an object that is already stored, so that nothing connects to an
/// unacknowledged URL on a cluster without the webhook. Everything that is about to
/// use a repository has to ask, not only the repository's own reconciler: a parked
/// repository keeps its `Ready` phase.
///
/// A malformed `spec.backend.kopiaServer.url` is reported by [`validate_backend`],
/// not here.
pub fn validate_repository_pin(repo: AnyRepository<'_>) -> ValidationResult {
    let backend = repo.spec_backend();
    let mismatch = |pinned: ObservedRepositoryId, expected| {
        Err(ServerAccessError::PinMismatch {
            backend: backend.kind_str(),
            pinned: pinned.to_string(),
            expected,
        }
        .into())
    };
    match (backend.split(), repo.observed_id()) {
        (_, None) | (BackendRef::Direct(_), Some(ObservedRepositoryId::Direct(_))) => Ok(()),
        (BackendRef::Server(_), Some(pinned @ ObservedRepositoryId::Direct(_))) => {
            mismatch(pinned, "direct storage")
        }
        (
            BackendRef::Direct(_),
            Some(
                pinned @ (ObservedRepositoryId::Server(_)
                | ObservedRepositoryId::UnreadableServer(_)),
            ),
        ) => mismatch(pinned, "a kopia server"),
        (
            BackendRef::Server(server),
            Some(
                pinned @ (ObservedRepositoryId::Server(_)
                | ObservedRepositoryId::UnreadableServer(_)),
            ),
        ) => {
            let Ok(url) = ServerUrl::parse(&server.url) else {
                return Ok(());
            };
            validate_server_pin(&pinned, &url, repo.meta().annotations.as_ref())
        }
    }
}

/// [`validate_repository_pin`] for a server at `url`. A pin nobody can read matches no
/// URL, so it needs the acknowledgement like a changed one.
fn validate_server_pin(
    pinned: &ObservedRepositoryId,
    url: &ServerUrl,
    annotations: Option<&BTreeMap<String, String>>,
) -> ValidationResult {
    if pinned.is_server_at(url) || server_url_change_acknowledged(annotations, url) {
        return Ok(());
    }
    let url = url.to_string();
    Err(match pinned {
        ObservedRepositoryId::UnreadableServer(pin) => ServerAccessError::PinUnreadable {
            pinned: pin.as_str().to_string(),
            url,
        },
        ObservedRepositoryId::Direct(_) | ObservedRepositoryId::Server(_) => {
            ServerAccessError::UrlChangeNotAcknowledged { url }
        }
    }
    .into())
}

/// A repository in use whose kopia server URL changed must have connected to the new one
/// before anything else does: `status.uniqueId` moves with the first connect that works.
///
/// For whoever uses the repository, on top of [`validate_repository_pin`]. The
/// repository's own reconciler does not ask, since it makes that connect.
pub fn validate_server_connected(repo: AnyRepository<'_>) -> ValidationResult {
    let (BackendRef::Server(server), Some(pinned)) =
        (repo.spec_backend().split(), repo.observed_id())
    else {
        return Ok(());
    };
    match ServerUrl::parse(&server.url) {
        Ok(url) if !pinned.is_server_at(&url) => Err(ServerAccessError::UrlNotConnectedYet {
            url: url.to_string(),
        }
        .into()),
        Ok(_) | Err(_) => Ok(()),
    }
}

/// An UPDATE may not move between direct storage and a kopia server. The CRD
/// carries the same rule in CEL, for clusters that run without the webhook.
pub(super) fn validate_access_kind_unchanged(old: &Backend, new: &Backend) -> ValidationResult {
    match (old.kopia_server(), new.kopia_server()) {
        (None, None) | (Some(_), Some(_)) => Ok(()),
        (Some(_), None) | (None, Some(_)) => Err(ServerAccessError::AccessKindChanged {
            from: old.kind_str(),
            to: new.kind_str(),
        }
        .into()),
    }
}

/// An UPDATE may change a server's URL only when the
/// [`ALLOW_SERVER_URL_CHANGE_ANNOTATION`] names the new one, because kopia gives
/// no ID to prove that the new server holds the same repository.
///
/// `old_unique_id` is the stored `status.uniqueId`. Nothing has to be
/// acknowledged while it is empty (a typo in a URL that never connected), or
/// when the edit goes back to the URL it pins. A malformed new URL is reported by
/// [`validate_backend`], not here.
pub fn validate_server_url_change(
    old: &Backend,
    new: &Backend,
    old_unique_id: Option<&str>,
    annotations: Option<&BTreeMap<String, String>>,
) -> ValidationResult {
    let (Some(old), Some(new)) = (old.kopia_server(), new.kopia_server()) else {
        return Ok(());
    };
    if old.url == new.url {
        return Ok(());
    }
    let Ok(url) = ServerUrl::parse(&new.url) else {
        return Ok(());
    };
    if ServerUrl::parse(&old.url).is_ok_and(|old| old == url) {
        return Ok(());
    }
    let same_repository = old_unique_id
        .and_then(ObservedRepositoryId::parse)
        .is_none_or(|pinned| pinned.is_server_at(&url));
    if same_repository || server_url_change_acknowledged(annotations, &url) {
        return Ok(());
    }
    Err(ServerAccessError::UrlChangeNotAcknowledged {
        url: url.to_string(),
    }
    .into())
}

/// Whether the annotations acknowledge moving to `url`. Both spellings are
/// normalized, so a trailing `/` does not matter. The value names one URL, so it
/// expires by itself at the next change.
pub fn server_url_change_acknowledged(
    annotations: Option<&BTreeMap<String, String>>,
    url: &ServerUrl,
) -> bool {
    annotations
        .and_then(|a| a.get(ALLOW_SERVER_URL_CHANGE_ANNOTATION))
        .and_then(|value| ServerUrl::parse(value.trim()).ok())
        .is_some_and(|acknowledged| acknowledged == *url)
}

/// `consumer` may only refer to a repository kopia opens itself. `backend` is the
/// referenced repository's.
pub fn validate_storage_consumer(
    consumer: StorageOnlyConsumer,
    reference: &RepositoryRef,
    backend: &Backend,
) -> ValidationResult {
    match backend.kopia_server() {
        None => Ok(()),
        Some(_) => Err(storage_consumer_error(consumer, reference)),
    }
}

/// What [`validate_storage_consumer`] answers for a repository already known to be
/// behind a kopia server.
pub fn storage_consumer_error(
    consumer: StorageOnlyConsumer,
    reference: &RepositoryRef,
) -> ValidationError {
    ServerAccessError::ConsumerNeedsStorage {
        consumer,
        repository: label(reference),
    }
    .into()
}

/// Whether a pod in `consumer_namespace` may load credentials for the repository
/// `reference`, whose namespace is filled in, or absent for a `ClusterRepository`.
///
/// A pod reads a Secret of the same name in its own namespace. The owner of a namespaced
/// `Repository` writes that name, the key and, behind a kopia server, the address the
/// value is sent to. From another namespace that would let them read its Secrets, so it is
/// refused, whichever namespace the reference to the Secret names. A `ClusterRepository`
/// is written by cluster admins, who can read those anyway. Direct storage keeps its
/// rules: there the value decrypts a repository, and is not sent anywhere.
pub fn validate_credentials_namespace(
    reference: &RepositoryRef,
    backend: &Backend,
    consumer_namespace: &str,
) -> ValidationResult {
    match (reference.kind, backend.split()) {
        (RepositoryKind::ClusterRepository, _) | (_, BackendRef::Direct(_)) => Ok(()),
        (RepositoryKind::Repository, BackendRef::Server(_)) => {
            let namespace = reference.namespace.as_deref().unwrap_or_default();
            if namespace == consumer_namespace {
                return Ok(());
            }
            Err(ServerAccessError::ForeignNamespace {
                repository: format!("{namespace}/{}", reference.name),
                consumer: consumer_namespace.to_string(),
            }
            .into())
        }
    }
}

/// Whether [`validate_policy_for_repository`] can refuse `spec` at all. Lets a caller
/// that would have to fetch the repository first leave that out.
pub fn policy_needs_repository_check(spec: &SnapshotPolicySpec) -> bool {
    spec.upload
        .as_ref()
        .is_some_and(|u| u.max_parallel_snapshots.is_some())
}

/// The policy knobs one of its repositories cannot honor. `backend` is the
/// referenced repository's.
///
/// kopia keeps `maxParallelSnapshots` on `username@hostname`, which every policy
/// shares under `snapshotIdentity: Login`.
pub fn validate_policy_for_repository(
    spec: &SnapshotPolicySpec,
    reference: &RepositoryRef,
    backend: &Backend,
) -> ValidationResult {
    let limited = policy_needs_repository_check(spec);
    match backend.kopia_server().map(|s| s.snapshot_identity) {
        Some(SnapshotIdentityMode::Login) if limited => {
            Err(ServerAccessError::SharedIdentityLimit {
                repository: label(reference),
            }
            .into())
        }
        Some(SnapshotIdentityMode::Login | SnapshotIdentityMode::PerPolicy) | None => Ok(()),
    }
}

/// `Repository media/nas`, or `ClusterRepository nas`.
fn label(reference: &RepositoryRef) -> String {
    let kind = reference.kind.kind_str();
    match reference.namespace.as_deref() {
        Some(ns) => format!("{kind} {ns}/{}", reference.name),
        None => format!("{kind} {}", reference.name),
    }
}
