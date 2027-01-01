//! The `Repository` / `ClusterRepository` aggregate validators and the shared half
//! they are both built on.

use super::kopia_server::access_errors;
use crate::backend::Backend;
use crate::cluster_repository::{AllowedNamespaces, ClusterRepositorySpec};
use crate::common::{CreateBehavior, Encryption, MoverDefaults, RepositoryKind, RepositoryMode};
use crate::error::{RepositoryError, ValidationError};
use crate::maintenance::RepositoryMaintenanceSpec;
use crate::repository::{RepositoryHealthSpec, RepositorySpec};
use crate::seed::SeedSpec;
use crate::validate::*;

/// The fields both repository kinds share, borrowed from either spec so the
/// common half of [`validate_repository`] / [`validate_cluster_repository`]
/// is written once. The content of `server` is absent on purpose: its type
/// differs per kind, so each wrapper validates it and hands the errors in.
pub(super) struct RepoSpecView<'a> {
    pub(super) backend: &'a Backend,
    pub(super) maintenance: Option<&'a RepositoryMaintenanceSpec>,
    pub(super) catalog: Option<&'a crate::common::CatalogBounds>,
    pub(super) identity_defaults: Option<&'a crate::common::IdentityDefaults>,
    pub(super) mover_defaults: Option<&'a MoverDefaults>,
    pub(super) mode: RepositoryMode,
    pub(super) parameters: Option<&'a crate::repository::RepositoryParameters>,
    pub(super) health: Option<&'a RepositoryHealthSpec>,
    pub(super) concurrency: Option<&'a crate::common::ConcurrencySpec>,
    pub(super) bootstrap: Option<&'a crate::repository::BootstrapSpec>,
    pub(super) schedule_defaults: Option<&'a crate::common::ScheduleDefaults>,
    pub(super) seed: Option<&'a SeedSpec>,
    pub(super) create: Option<&'a CreateBehavior>,
    pub(super) encryption: Option<&'a Encryption>,
    /// Whether `spec.server` is set; its content differs per kind.
    pub(super) hosts_server: bool,
}

/// Expands to a [`RepoSpecView`] over any spec carrying the shared fields
/// (both kinds name them identically).
macro_rules! repo_spec_view {
    ($spec:expr) => {{
        let s = $spec;
        RepoSpecView {
            backend: &s.backend,
            maintenance: s.maintenance.as_ref(),
            catalog: s.catalog.as_ref(),
            identity_defaults: s.identity_defaults.as_ref(),
            mover_defaults: s.mover_defaults.as_ref(),
            mode: s.mode,
            parameters: s.parameters.as_ref(),
            health: s.health.as_ref(),
            concurrency: s.concurrency.as_ref(),
            bootstrap: s.bootstrap.as_ref(),
            schedule_defaults: s.schedule_defaults.as_ref(),
            seed: s.seed.as_ref(),
            create: s.create.as_ref(),
            encryption: s.encryption.as_ref(),
            hosts_server: s.server.is_some(),
        }
    }};
}

impl<'a> From<&'a RepositorySpec> for RepoSpecView<'a> {
    fn from(spec: &'a RepositorySpec) -> Self {
        repo_spec_view!(spec)
    }
}

impl<'a> From<&'a ClusterRepositorySpec> for RepoSpecView<'a> {
    fn from(spec: &'a ClusterRepositorySpec) -> Self {
        repo_spec_view!(spec)
    }
}

/// Validate a `Repository` spec, accumulating all problems (ADR §3.1).
pub fn validate_repository(spec: &RepositorySpec) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    if let Err(e) = validate_repository_no_inline_retention(spec) {
        errs.push(e);
    }
    let server_errs = spec
        .server
        .as_ref()
        .map(|server| validate_server(server, spec.mode))
        .unwrap_or_default();
    errs.extend(validate_repository_common(
        spec.into(),
        RepositoryKind::Repository,
        server_errs,
    ));
    errs
}

/// The shared aggregate behind [`validate_repository`] and
/// [`validate_cluster_repository`]: every rule over a field both kinds carry.
/// Context strings are derived from `kind` ("Repository …" /
/// "ClusterRepository …"). `server_errs` (the kind-specific `spec.server`
/// checks) are spliced in at their historical position, after the
/// `moverDefaults` resources check.
fn validate_repository_common(
    v: RepoSpecView<'_>,
    kind: RepositoryKind,
    server_errs: Vec<ValidationError>,
) -> Vec<ValidationError> {
    let label = kind.kind_str();
    let cluster_scoped = match kind {
        RepositoryKind::Repository => false,
        RepositoryKind::ClusterRepository => true,
    };
    let mut errs = Vec::new();
    if let Err(e) = validate_backend(v.backend) {
        errs.push(e);
    }
    errs.extend(access_errors(&v));
    // On a kopia server these blocks are refused whole by `access_errors`, so
    // problems inside them would only be noise.
    let direct = v.backend.kopia_server().is_none();
    if let Some(m) = v.maintenance {
        errs.extend(validate_repository_maintenance(m, cluster_scoped));
    }
    if let Some(c) = v.catalog {
        errs.extend(validate_catalog_bounds(c, cluster_scoped));
    }
    // Identity CEL expressions must compile + trial-evaluate to a string at admission
    // (ADR-0004 §5), so a typo / out-of-scope variable is rejected on `kubectl apply`.
    if let Some(id) = v.identity_defaults {
        if let Some(expr) = &id.hostname_expr
            && let Err(e) = crate::identity::validate_identity_expr(expr)
        {
            errs.push(e);
        }
        if let Some(expr) = &id.username_expr
            && let Err(e) = crate::identity::validate_identity_expr(expr)
        {
            errs.push(e);
        }
        // `cluster` becomes part of the default hostname (`<namespace>.<cluster>`)
        // and `classify_hostname` splits on the first `.`, so it must be a clean
        // RFC 1123 label with no dot of its own (M1/M5).
        if let Some(cluster) = &id.cluster
            && let Err(e) = validate_cluster_name(cluster)
        {
            errs.push(e);
        }
    }
    errs.extend(validate_foreign_snapshots_cluster_coupling(
        v.catalog,
        v.identity_defaults.and_then(|id| id.cluster.as_deref()),
    ));
    if let Some(md) = v.mover_defaults
        && let Some(res) = &md.resources
        && let Err(e) = validate_resources(res, &format!("{label} moverDefaults"))
    {
        errs.push(e);
    }
    if direct {
        errs.extend(server_errs);
        errs.extend(validate_repository_parameters(
            v.parameters,
            v.mode,
            v.backend,
            label,
        ));
    }
    if let Err(e) = validate_repository_health(v.health, label) {
        errs.push(e);
    }
    errs.extend(validate_repository_concurrency(v.concurrency, label));
    if let Some(b) = v.bootstrap
        && let Some(fp) = &b.failure_policy
        && let Err(e) = validate_failure_policy(fp, &format!("{label} spec.bootstrap"))
    {
        errs.push(e);
    }
    if let Err(e) = validate_timezone(v.schedule_defaults.and_then(|d| d.timezone.as_deref())) {
        errs.push(e);
    }
    // `scheduleDefaults.jitter` is a NEW field, so both its parse and its 24h bound
    // are safe in this shared aggregate: no stored repository can carry a value
    // these reject, and a reconciler re-running them can therefore brick nothing.
    // (The 24h bound on the pre-existing per-cron `jitter` fields is a different
    // story — see `validate::admission`.) The same new-field reasoning admits the
    // reserved-key rule on `moverDefaults.podLabels`/`podAnnotations`.
    //
    // Asymmetry worth naming: the `Repository` reconciler re-runs only a partial
    // validator set while `ClusterRepository` re-runs the whole aggregate, so these
    // rules are re-checked at reconcile for one kind and not the other. Acceptable —
    // the webhook covers both kinds identically, and that is the gate.
    if let Some(j) = v.schedule_defaults.and_then(|d| d.jitter.as_deref())
        && let Err(e) = validate_jitter_bounds("spec.scheduleDefaults.jitter", j)
    {
        errs.push(e);
    }
    if let Some(md) = v.mover_defaults {
        errs.extend(validate_pod_metadata(md));
    }
    errs.extend(validate_repository_caches(
        v.mover_defaults,
        v.maintenance.and_then(|m| m.mover.as_ref()),
    ));
    // #380: `spec.seed` rules derivable from the spec alone. The namespaced arm
    // of the co-resident seed-Secret rule and the migrate-mode self-reference
    // check need the CR's own namespace/name, so the webhook calls
    // `validate_seed_secret_namespace` / `validate_seed_not_self` separately. For
    // the cluster arm, a ClusterRepository's seed-source Secret must not pin a
    // namespace (its movers resolve credentials in the operator's own namespace,
    // which a cluster-scoped spec cannot name).
    if direct {
        errs.extend(validate_repository_seed(
            v.seed, v.backend, v.mode, v.create, kind,
        ));
    }
    errs
}

/// Validate a `ClusterRepository` spec, accumulating all problems (ADR §3.2).
///
/// `All(false)` is rejected as meaningless (SKILL: "`false` is rejected by webhook").
pub fn validate_cluster_repository(spec: &ClusterRepositorySpec) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    if let AllowedNamespaces::All(false) = spec.allowed_namespaces {
        errs.push(ValidationError::MissingRequiredField {
            field: "allowedNamespaces.all must be true to grant access (false is meaningless)"
                .to_string(),
        });
    }
    let mut server_errs = Vec::new();
    if let Some(server) = &spec.server {
        if server.namespace.trim().is_empty() {
            server_errs.push(RepositoryError::ServerNamespaceRequired.into());
        }
        server_errs.extend(validate_server(&server.server, spec.mode));
    }
    errs.extend(validate_repository_common(
        spec.into(),
        RepositoryKind::ClusterRepository,
        server_errs,
    ));
    errs
}

// --- spec.seed (#380) -------------------------------------------------------
