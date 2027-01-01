//! `spec.seed` on a `Repository` / `ClusterRepository`.

use crate::backend::{Backend, DirectBackend};
use crate::common::{CreateBehavior, RepositoryKind, RepositoryMode, RepositoryRef};
use crate::error::{
    SeedError, ServerAccessError, StorageOnlyField, ValidationError, ValidationResult,
};
use crate::seed::{SeedSource, SeedSpec, SeedSyncOptions};
use crate::validate::*;

/// Validate `spec.seed` on a `Repository`/`ClusterRepository`, accumulating
/// every independent problem.
///
/// Everything here is derivable from the spec alone, so both aggregate
/// validators call it and the controller gets it for free on its defensive
/// re-validation. Two seed rules are NOT derivable and live beside it as
/// separately-callable helpers the webhook invokes with the request's context:
/// [`validate_seed_secret_namespace`] (the namespaced arm of the co-resident
/// Secret rule) and [`validate_seed_not_self`] (migrate-mode self-reference).
///
/// The rules, and why each exists:
///
/// * A repository behind a kopia server cannot be seeded at all.
/// * A seed runs in a mover Job, so neither the repository nor a filesystem
///   seed source may be a **bare path** — nothing would be mounted at it.
/// * `mode: ReadOnly` and seeding are contradictory.
/// * A mode-specific tuning block (`sync`/`migrate`/`credentialProjection`)
///   paired with the other mode's source would be inert.
/// * Blob mode inherits the mirror's repository format, so explicit
///   `create.{splitter,hash,encryption,ecc}` would be inert too.
/// * Blob mode must not read its own storage, must not collide on an in-pod
///   mount path, and must not mix workload identity with static keys in the one
///   seeding pod (the same three rules a `RepositoryReplication` gets, for the
///   same reason: one pod, two backends).
/// * A `ClusterRepository`'s seed-source Secret must not pin a namespace — a
///   cluster-scoped repository resolves credentials in the operator namespace,
///   which the spec cannot name.
pub fn validate_repository_seed(
    seed: Option<&SeedSpec>,
    repo_backend: &Backend,
    mode: RepositoryMode,
    create: Option<&CreateBehavior>,
    kind: RepositoryKind,
) -> Vec<ValidationError> {
    let Some(seed) = seed else {
        return Vec::new();
    };
    if repo_backend.kopia_server().is_some() {
        let field = StorageOnlyField::Seed;
        return vec![ServerAccessError::FieldNeedsStorage { field }.into()];
    }
    let mut errs = Vec::new();
    if let Some(fs) = repo_backend.in_process_filesystem() {
        errs.push(ValidationError::Seed(
            SeedError::SeedRequiresMountableRepository {
                path: fs.path.clone(),
            },
        ));
    }
    if !mode.allows_writes() {
        errs.push(SeedError::SeedOnReadOnlyRepository.into());
    }
    errs.extend(seed_tuning_pairing(seed));
    if let Some(fp) = &seed.failure_policy
        && let Err(e) = validate_failure_policy(fp, &format!("{} spec.seed", kind.kind_str()))
    {
        errs.push(e);
    }
    // Exhaustive over `SeedSource`: a new seed source cannot compile until its
    // per-mode rules are decided here.
    match &seed.from {
        SeedSource::Backend(b) => {
            errs.extend(validate_seed_blob_source(b, repo_backend, create, kind));
            if let Some(sync) = &seed.sync {
                errs.extend(validate_seed_sync_options(sync));
            }
        }
        SeedSource::Repository(r) => {
            if let Err(e) = validate_repository_ref(r) {
                errs.push(e);
            }
            if let Some(p) = seed.migrate.as_ref().and_then(|m| m.parallel)
                && let Some(e) =
                    require_min("spec.seed.migrate.parallel", p.into(), NumericBound::Count)
            {
                errs.push(e);
            }
            // Per-side seed caps, the same "a rate is >= 1" rule the throttle
            // knobs carry everywhere. Validated per side so the message names
            // the side that is wrong: `source` is the REPLICA being read,
            // `destination` this repository — and mixing them up is the likely
            // authoring mistake.
            if let Some(throttle) = seed.migrate.as_ref().and_then(|m| m.throttle.as_ref()) {
                for (side, block) in [
                    ("source", throttle.source.as_ref()),
                    ("destination", throttle.destination.as_ref()),
                ] {
                    if let Some(block) = block {
                        errs.extend(validate_throttle(
                            &format!("spec.seed.migrate.throttle.{side}"),
                            block,
                        ));
                    }
                }
            }
        }
    }
    errs
}

/// A mode-specific `spec.seed` block must match the `from` variant it tunes, or
/// it is an inert field. `credentialProjection` is refused only when actually
/// enabled: an explicit `enabled: false` requests nothing and stays legal so a
/// GitOps template can emit the block unconditionally.
fn seed_tuning_pairing(seed: &SeedSpec) -> Vec<ValidationError> {
    // The `from` key this seed actually sets.
    let actual = match &seed.from {
        SeedSource::Backend(_) => SEED_FROM_BACKEND,
        SeedSource::Repository(_) => SEED_FROM_REPOSITORY,
    };
    // (tuning field, the `from` key it belongs to, whether it is present).
    // `expected` is carried in the row rather than re-derived from `field`, so a
    // fourth tuning block cannot silently inherit the wrong expectation.
    let rows: [(&str, &str, bool); 3] = [
        ("sync", SEED_FROM_BACKEND, seed.sync.is_some()),
        ("migrate", SEED_FROM_REPOSITORY, seed.migrate.is_some()),
        (
            "credentialProjection",
            SEED_FROM_REPOSITORY,
            seed.credential_projection
                .as_ref()
                .is_some_and(|p| p.enabled),
        ),
    ];
    rows.into_iter()
        .filter(|(_, expected, present)| *present && *expected != actual)
        .map(|(field, expected, _)| {
            ValidationError::Seed(SeedError::SeedTuningNotApplicable {
                field: field.to_string(),
                expected_source: expected.to_string(),
                actual_source: actual.to_string(),
            })
        })
        .collect()
}

/// The two `spec.seed.from` wire keys, named once so the pairing table and its
/// messages cannot drift from the externally-tagged [`SeedSource`] variants.
const SEED_FROM_BACKEND: &str = "backend";
/// See [`SEED_FROM_BACKEND`].
const SEED_FROM_REPOSITORY: &str = "repository";

/// Blob-mode (`seed.from.backend`) rules: the source backend is well-formed and
/// mountable, its credential Secret is reachable for a cluster-scoped
/// repository, it is not this repository's own storage, it does not collide on
/// an in-pod mount path, its auth pairs safely with the local backend in one
/// pod, its `sync` knobs are positive, and `spec.create`'s format algorithms are
/// not silently discarded.
fn validate_seed_blob_source(
    source: &DirectBackend,
    repo_backend: &Backend,
    create: Option<&CreateBehavior>,
    kind: RepositoryKind,
) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    if let Err(e) = validate_direct_backend(source) {
        errs.push(e);
    }
    if let Some(fs) = source.in_process_filesystem() {
        errs.push(ValidationError::Seed(
            SeedError::SeedSourceRequiresMountableBackend {
                path: fs.path.clone(),
            },
        ));
    }
    // A ClusterRepository's movers resolve credentials in the operator's own
    // namespace, which a cluster-scoped spec cannot name — so the seed Secret
    // must not pin one. The namespaced arm needs the CR's namespace and lives in
    // `validate_seed_secret_namespace`.
    if kind == RepositoryKind::ClusterRepository
        && let Some(secret) = source.auth_secret_ref()
        && let Some(ns) = secret.namespace.as_deref()
    {
        errs.push(ValidationError::Seed(
            SeedError::SeedSourceSecretNamespaceForbidden {
                secret: secret.name.clone(),
                namespace: ns.to_string(),
            },
        ));
    }
    // One pod carries both credential sets and both mounts, so the shared pair
    // rules apply verbatim. `PairKind::Seed` only changes what each rejection
    // says — `spec.seed.from.backend` and the seeding Job, not "destination"
    // and a replication mover that never runs (#380).
    errs.extend(backend_pair(
        repo_backend,
        &Backend::from(source.clone()),
        PairKind::Seed,
    ));
    let inert = inert_create_fields(create);
    if !inert.is_empty() {
        errs.push(SeedError::SeedCreateOptionsInert { fields: inert }.into());
    }
    errs
}

/// The `spec.create.*` format algorithms a blob-mode seed would discard (the
/// copy inherits the mirror's repository-format blob). `create.enabled` is NOT
/// in the set: a seed-armed bootstrap never falls back to `create`, so the flag
/// keeps its ordinary meaning for every later connect.
fn inert_create_fields(create: Option<&CreateBehavior>) -> Vec<String> {
    let Some(c) = create else {
        return Vec::new();
    };
    [
        ("create.splitter", c.splitter.is_some()),
        ("create.hash", c.hash.is_some()),
        ("create.encryption", c.encryption.is_some()),
        ("create.ecc", c.ecc.is_some()),
    ]
    .into_iter()
    .filter(|(_, set)| *set)
    .map(|(field, _)| field.to_string())
    .collect()
}

/// Blob-mode `sync` knobs are positive counts/rates. Split out of
/// [`validate_repository_seed`] because it is called for the blob arm only.
fn validate_seed_sync_options(sync: &SeedSyncOptions) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    if let Some(p) = sync.parallel
        && let Some(e) = require_min("spec.seed.sync.parallel", p.into(), NumericBound::Count)
    {
        errs.push(e);
    }
    if let Some(s) = sync.max_download_speed_bytes_per_second
        && let Some(e) = require_min(
            "spec.seed.sync.maxDownloadSpeedBytesPerSecond",
            s,
            NumericBound::RatePerSecond,
        )
    {
        errs.push(e);
    }
    if let Some(s) = sync.max_upload_speed_bytes_per_second
        && let Some(e) = require_min(
            "spec.seed.sync.maxUploadSpeedBytesPerSecond",
            s,
            NumericBound::RatePerSecond,
        )
    {
        errs.push(e);
    }
    errs
}

/// The namespaced arm of the co-resident seed-Secret rule: a `Repository`'s
/// blob-mode seed source Secret must be unset or name the repository's OWN
/// namespace, because the seeding Job runs there and `envFrom` is
/// namespace-local. Needs the CR's namespace, which the spec does not carry, so
/// the webhook calls it with `req.namespace` (the cluster-scoped arm — "must be
/// unset" — is fully spec-derivable and lives in
/// [`validate_repository_seed`]).
///
/// ```
/// use kopiur_api::seed::{SeedSpec, SeedSource};
/// use kopiur_api::validate::validate_seed_secret_namespace;
///
/// let seed_with = |ns: serde_json::Value| -> SeedSpec {
///     let from: SeedSource = serde_json::from_value(serde_json::json!({
///         "backend": { "s3": { "bucket": "mirror", "auth": { "secretRef": ns } } }
///     }))
///     .unwrap();
///     SeedSpec { from, sync: None, migrate: None, allow_empty_source: false,
///                failure_policy: None, credential_projection: None }
/// };
/// // Unset namespace = "the repository's own" → fine.
/// let ok = seed_with(serde_json::json!({ "name": "mirror-creds" }));
/// assert!(validate_seed_secret_namespace(Some(&ok), "backups").is_ok());
/// // Same namespace spelled out → also fine.
/// let same = seed_with(serde_json::json!({ "name": "mirror-creds", "namespace": "backups" }));
/// assert!(validate_seed_secret_namespace(Some(&same), "backups").is_ok());
/// // Another namespace → the Job could never read it.
/// let other = seed_with(serde_json::json!({ "name": "mirror-creds", "namespace": "elsewhere" }));
/// assert!(validate_seed_secret_namespace(Some(&other), "backups").is_err());
/// ```
pub fn validate_seed_secret_namespace(
    seed: Option<&SeedSpec>,
    repository_namespace: &str,
) -> ValidationResult {
    let Some(source) = seed.and_then(crate::seed::seed_backend) else {
        return Ok(());
    };
    let Some(secret) = source.auth_secret_ref() else {
        return Ok(());
    };
    match secret.namespace.as_deref() {
        Some(ns) if ns != repository_namespace => {
            Err(SeedError::SeedSourceSecretNamespaceMismatch {
                secret: secret.name.clone(),
                namespace: ns.to_string(),
                repository_namespace: repository_namespace.to_string(),
            }
            .into())
        }
        _ => Ok(()),
    }
}

/// A migrate-mode seed must not point at the repository being defined. Uses the
/// shared [`crate::common::repo_key`] normalization, so a `Repository` naming
/// its own namespace explicitly and one omitting it are both caught. Needs the
/// CR's own identity, which the spec does not carry.
///
/// ```
/// use kopiur_api::common::RepositoryKind;
/// use kopiur_api::seed::{SeedSpec, SeedSource};
/// use kopiur_api::validate::validate_seed_not_self;
///
/// let seed = |from: serde_json::Value| -> SeedSpec {
///     SeedSpec { from: serde_json::from_value(from).unwrap(), sync: None, migrate: None,
///                allow_empty_source: false, failure_policy: None, credential_projection: None }
/// };
/// let itself = seed(serde_json::json!({ "repository": { "name": "nas" } }));
/// assert!(
///     validate_seed_not_self(Some(&itself), RepositoryKind::Repository, "nas", "backups")
///         .is_err()
/// );
/// let other = seed(serde_json::json!({ "repository": { "name": "offsite" } }));
/// assert!(
///     validate_seed_not_self(Some(&other), RepositoryKind::Repository, "nas", "backups").is_ok()
/// );
/// ```
pub fn validate_seed_not_self(
    seed: Option<&SeedSpec>,
    self_kind: RepositoryKind,
    self_name: &str,
    self_namespace: &str,
) -> ValidationResult {
    let Some(source) = seed.and_then(crate::seed::seed_repository_ref) else {
        return Ok(());
    };
    let own = RepositoryRef {
        kind: self_kind,
        name: self_name.to_string(),
        namespace: None,
    };
    if crate::common::repo_key(source, self_namespace)
        == crate::common::repo_key(&own, self_namespace)
    {
        return Err(SeedError::SeedSourceSelfReference {
            kind: source.kind.kind_str().to_string(),
            name: source.name.clone(),
        }
        .into());
    }
    Ok(())
}
