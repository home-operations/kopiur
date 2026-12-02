//! `RepoObject` for `ClusterRepository`: every cluster-scope fact the shared
//! storage lifecycle (`crate::repository::shared`) asks about.

use crate::catalog;
use crate::context::Context;
use crate::error::Result;
use crate::repository::shared::{CredsStep, RepoObject};
use kopiur_api::ClusterRepository;
use kopiur_api::common::{
    CatalogBounds, CreateBehavior, DeletionProtectionSpec, MoverDefaults, NamespaceDeletePolicy,
    RepositoryKind,
};
use kopiur_api::maintenance::RepositoryMaintenanceSpec;
use kopiur_api::repository::{
    AnyRepository, BootstrapSpec, RepositoryHealthSpec, RepositoryParameters,
};
use kube::Api;

use super::{cluster_maintenance_placement, cluster_secret_namespace};

/// Count of namespaces a `List`/`All` gate resolves to (selector requires a live
/// namespace list and is reported as 0 here without that lookup).
fn allowed_namespace_count(allowed: &kopiur_api::AllowedNamespaces) -> i64 {
    use kopiur_api::AllowedNamespaces;
    match allowed {
        AllowedNamespaces::List(ns) => ns.len() as i64,
        AllowedNamespaces::All(true) => -1, // sentinel: all
        AllowedNamespaces::All(false) => 0,
        AllowedNamespaces::Selector(_) => 0,
    }
}

/// The cluster-scoped kind's scope: no namespace of its own, so the bootstrap
/// Job runs in the credential Secret's namespace (explicit, else the
/// operator's), metric labels carry an empty namespace, the managed Maintenance
/// lands in `spec.maintenance.namespace` (else the operator's), and discovered
/// Snapshots are placed per `allowedNamespaces` / `catalog.fallbackNamespace`.
impl RepoObject for ClusterRepository {
    const KIND: RepositoryKind = RepositoryKind::ClusterRepository;
    const KIND_STR: &'static str = "ClusterRepository";
    const OWNER_LABEL: &'static str = "kopiur.home-operations.com/cluster-repository";
    const CREDS_STEP: CredsStep = CredsStep::PresenceOnly;

    fn any(&self) -> AnyRepository<'_> {
        AnyRepository::from(self)
    }
    fn status_json(&self) -> Option<serde_json::Value> {
        serde_json::to_value(&self.status).ok()
    }
    fn spec_create(&self) -> Option<&CreateBehavior> {
        self.spec.create.as_ref()
    }
    fn spec_catalog(&self) -> Option<&CatalogBounds> {
        self.spec.catalog.as_ref()
    }
    fn spec_health(&self) -> Option<&RepositoryHealthSpec> {
        self.spec.health.as_ref()
    }
    fn spec_bootstrap(&self) -> Option<&BootstrapSpec> {
        self.spec.bootstrap.as_ref()
    }
    fn spec_maintenance(&self) -> Option<&RepositoryMaintenanceSpec> {
        self.spec.maintenance.as_ref()
    }
    fn spec_mover_defaults(&self) -> Option<&MoverDefaults> {
        self.spec.mover_defaults.as_ref()
    }
    fn spec_parameters(&self) -> Option<&RepositoryParameters> {
        self.spec.parameters.as_ref()
    }
    fn spec_deletion_protection(&self) -> Option<&DeletionProtectionSpec> {
        self.spec.deletion_protection.as_ref()
    }
    fn spec_on_namespace_delete(&self) -> NamespaceDeletePolicy {
        self.spec.on_namespace_delete
    }
    fn status_unique_id(&self) -> Option<&str> {
        self.status.as_ref().and_then(|s| s.unique_id.as_deref())
    }
    fn status_last_reverify_at(&self) -> Option<&str> {
        self.status
            .as_ref()
            .and_then(|s| s.last_reverify_at.as_deref())
    }
    fn api(&self, client: &kube::Client) -> Api<Self> {
        Api::all(client.clone())
    }
    fn job_namespace(&self, ctx: &Context) -> Result<String> {
        cluster_secret_namespace(
            self.spec
                .encryption
                .password_secret_ref
                .namespace
                .as_deref(),
            ctx.operator_namespace.as_deref(),
        )
    }
    fn seed_source_default_ns(&self, ctx: &Context, job_ns: &str) -> String {
        // No namespace of its own: the operator's, else the Job's.
        ctx.operator_namespace
            .clone()
            .unwrap_or_else(|| job_ns.to_string())
    }
    fn maintenance_placement(&self, ctx: &Context) -> Option<String> {
        cluster_maintenance_placement(ctx, self)
    }
    fn scan_owner<'a>(&'a self, name: &'a str) -> catalog::ScanOwner<'a> {
        catalog::ScanOwner::ClusterRepository { name }
    }
    fn placement(&self) -> catalog::Placement<'_> {
        catalog::Placement::Cluster {
            allowed: &self.spec.allowed_namespaces,
            fallback: self
                .spec
                .catalog
                .as_ref()
                .and_then(|c| c.fallback_namespace.as_deref()),
        }
    }
    fn extra_status(&self) -> serde_json::Map<String, serde_json::Value> {
        serde_json::Map::from_iter([(
            "allowedNamespaceCount".to_string(),
            serde_json::json!(allowed_namespace_count(&self.spec.allowed_namespaces)),
        )])
    }
}
