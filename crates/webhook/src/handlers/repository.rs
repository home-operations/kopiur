//! `ClusterRepository` / `Repository` admission: create-time immutability,
//! server URL changes, seed rules, seed-source tenancy, and the identityDefaults edit guard.

use kopiur_api as api;

use api::backend::Backend;
use api::cluster_repository::ClusterRepositorySpec;
use api::common::RepositoryKind;
use api::error::{StorageOnlyConsumer, ValidationError};
use api::repository::RepositorySpec;

use super::decode::{
    decode_object_spec, decode_old_spec, object_name, object_namespace, raw_object,
};
use super::response::with_warnings;
use super::server_access::refuse_server_repositories;
use super::tenancy_gate::{DenialPrefix, apply_tenancy, tenancy_for};
use crate::error::{AdmissionError, AdmissionResult};
use crate::identity_repo_edit::{IdentityInputs, guard_repository_identity_edit};
use kube::Client;
use kube::core::DynamicObject;
use kube::core::admission::{AdmissionRequest, AdmissionResponse, Operation};

/// The kopia server URL edit guard, against the pin in the stored object's
/// status. Shared by both kinds, like the validator it calls.
fn server_url_change(
    req: &AdmissionRequest<DynamicObject>,
    obj: &DynamicObject,
    old: &Backend,
    new: &Backend,
) -> Option<ValidationError> {
    let old_unique_id = req
        .old_object
        .as_ref()
        .and_then(|o| o.data.pointer("/status/uniqueId"))
        .and_then(|id| id.as_str());
    let annotations = obj.metadata.annotations.as_ref();
    api::validate::validate_server_url_change(old, new, old_unique_id, annotations).err()
}

// --- ClusterRepository ------------------------------------------------------

pub(super) async fn handle_cluster_repository(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: ClusterRepositorySpec = decode_object_spec(obj, "ClusterRepository")?;

    // Decode the old spec once (UPDATE only) — reused by both the create-time
    // immutability check and the identityDefaults edit guard below.
    let old_spec = (req.operation == Operation::Update)
        .then(|| decode_old_spec::<ClusterRepositorySpec>(req))
        .flatten();

    let mut errs = api::validate::validate_cluster_repository(&spec);
    errs.extend(api::validate::validate_cache_legacy_budgets_for(
        &spec,
        old_spec.as_ref(),
    ));
    // Create-time immutability (ADR-0005 §7): on UPDATE, reject changes to
    // `create.{splitter,hash,encryption,ecc}` — kopia bakes them into the repository
    // format. The password Secret reference is intentionally NOT locked (a rename with
    // identical content must pass). CREATE has no old object, so the check is UPDATE-only.
    if let Some(old) = &old_spec {
        errs.extend(api::validate::validate_cluster_repository_immutability(
            old, &spec,
        ));
        errs.extend(server_url_change(req, obj, &old.backend, &spec.backend));
    }
    // #380: a migrate-mode seed must not name the ClusterRepository being
    // defined. Needs the object's own name, which the spec does not carry.
    //
    // Deliberately NO `tenancy_for` here, unlike `handle_repository` below: the
    // gate answers "may THIS namespace use that ClusterRepository", and a
    // cluster-scoped author has no consumer namespace — `tenancy_for` would
    // return `NoConsumerNamespace` and deny every cluster-to-cluster seed. The
    // author of a `ClusterRepository` is already the privileged party the gate
    // exists to protect namespaces FROM.
    if let Err(e) = api::validate::validate_seed_not_self(
        spec.seed.as_ref(),
        RepositoryKind::ClusterRepository,
        object_name(req, obj),
        "",
    ) {
        errs.push(e);
    }
    if !errs.is_empty() {
        return Err(AdmissionError::Invalid(errs));
    }

    let mut warnings =
        api::validate::repository_warnings(&spec.backend, spec.mover_defaults.as_ref());

    if let Some(source) = spec.seed.as_ref().and_then(api::seed::seed_repository_ref) {
        refuse_server_repositories(req, &[(StorageOnlyConsumer::SeedSource, source)], client)
            .await?;
    }

    // Identity edit guard (silent fleet-wide re-identification), for both
    // identityDefaults and a kopia server's snapshotIdentity/login: editing
    // identityDefaults on a live ClusterRepository re-resolves every consumer
    // SnapshotPolicy's identity on its next backup with no per-policy edit to
    // acknowledge it — reject unless the repository carries the
    // allow-identity-change annotation. UPDATE-only (see
    // `identity_repo_edit`'s module doc for the accepted CREATE residual gap:
    // a delete + re-apply has no oldObject to diff, so it bypasses this guard by
    // design). Degrades to allow when there is no client or the consumer LIST
    // fails (fail-open, same posture as the fork/collision guards).
    if let Some(old) = &old_spec {
        warnings.extend(
            guard_repository_identity_edit(
                client,
                RepositoryKind::ClusterRepository,
                object_name(req, obj),
                "",
                IdentityInputs {
                    defaults: old.identity_defaults.as_ref(),
                    backend: &old.backend,
                },
                IdentityInputs {
                    defaults: spec.identity_defaults.as_ref(),
                    backend: &spec.backend,
                },
                obj.metadata.annotations.as_ref(),
            )
            .await?,
        );
    }

    Ok(with_warnings(resp, warnings))
}

// --- Repository -------------------------------------------------------------

pub(super) async fn handle_repository(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: RepositorySpec = decode_object_spec(obj, "Repository")?;

    // Decode the old spec once (UPDATE only) — reused by both the create-time
    // immutability check and the identityDefaults edit guard below.
    let old_spec = (req.operation == Operation::Update)
        .then(|| decode_old_spec::<RepositorySpec>(req))
        .flatten();

    let mut errs = api::validate::validate_repository(&spec);
    errs.extend(api::validate::validate_cache_legacy_budgets_for(
        &spec,
        old_spec.as_ref(),
    ));
    // Create-time immutability (ADR-0005 §7), UPDATE-only: `create.*` algorithms only;
    // the password Secret reference is mutable (a rename with identical content passes).
    if let Some(old) = &old_spec {
        errs.extend(api::validate::validate_repository_immutability(old, &spec));
        errs.extend(server_url_change(req, obj, &old.backend, &spec.backend));
    }
    // #380: the two `spec.seed` rules that need this request's own identity —
    // the seeding Job runs in this namespace and reads its blob-source Secret
    // via namespace-local `envFrom`, and a migrate seed must not name this very
    // Repository. Everything else about `spec.seed` is already covered by
    // `validate_repository` above.
    let repo_namespace = object_namespace(req, obj);
    if let Err(e) =
        api::validate::validate_seed_secret_namespace(spec.seed.as_ref(), repo_namespace)
    {
        errs.push(e);
    }
    if let Err(e) = api::validate::validate_seed_not_self(
        spec.seed.as_ref(),
        RepositoryKind::Repository,
        object_name(req, obj),
        repo_namespace,
    ) {
        errs.push(e);
    }
    if !errs.is_empty() {
        return Err(AdmissionError::Invalid(errs));
    }

    // Tenancy: a namespaced Repository seeding from a cluster-scoped
    // `ClusterRepository` is a CONSUMER of it — the seed mover reads that
    // repository's snapshots into this namespace — so it goes through the same
    // fail-closed `allowedNamespaces` gate as any other consumer ref (mirroring
    // the `SnapshotReplication` gates above). A `Repository` seed source is not
    // gated here, exactly as elsewhere.
    let mut warnings =
        api::validate::repository_warnings(&spec.backend, spec.mover_defaults.as_ref());
    if let Some(seed) = &spec.seed
        && let Some(source) = api::seed::seed_repository_ref(seed)
    {
        apply_tenancy(
            tenancy_for(source, req.namespace.as_deref(), client).await,
            source,
            "spec.seed.from.repository",
            DenialPrefix::Field,
            &mut warnings,
        )?;
        refuse_server_repositories(req, &[(StorageOnlyConsumer::SeedSource, source)], client)
            .await?;
    }

    // identityDefaults edit guard (silent re-identification): same rule as
    // `handle_cluster_repository` above. The consumer SnapshotPolicy LIST is
    // cluster-wide, not scoped to this Repository's own namespace —
    // `RepositoryRef.namespace` is a documented, supported cross-namespace
    // reference (see `api::common::RepositoryRef`), so a namespaced
    // Repository's consumers are NOT confined to its own namespace. This
    // mirrors the pre-existing collision guard
    // (`identity_collision::check_identity_collision` uses `Api::all`
    // unconditionally). Degrades to allow (fail-open) when there is no client
    // or the LIST fails — including a 403 under a namespaced Role install —
    // same posture as the fork/collision guards (see
    // `identity_repo_edit::affected_consumers`'s doc).
    if let Some(old) = &old_spec {
        warnings.extend(
            guard_repository_identity_edit(
                client,
                RepositoryKind::Repository,
                object_name(req, obj),
                repo_namespace,
                IdentityInputs {
                    defaults: old.identity_defaults.as_ref(),
                    backend: &old.backend,
                },
                IdentityInputs {
                    defaults: spec.identity_defaults.as_ref(),
                    backend: &spec.backend,
                },
                obj.metadata.annotations.as_ref(),
            )
            .await?,
        );
    }

    Ok(with_warnings(resp, warnings))
}
