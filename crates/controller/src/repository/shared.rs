//! The seam between the two repository kinds (WI-26).
//!
//! `Repository` and `ClusterRepository` run ONE storage lifecycle — the
//! mover-bootstrap state machine ([`super::bootstrap`]), the in-process
//! bare-path filesystem arm ([`super::inprocess`]), the catalog scan and the
//! status writers ([`super::status`]) — and used to carry two hand-copied
//! implementations of it that drifted (the cluster in-process arm silently lost
//! the maintenance-owner self-heal and index-blob health; the cluster finalize
//! stamped `storageStats.snapshotCount` outside a catalog scan). Everything that
//! genuinely differs between the kinds is a *scope* fact, and every scope fact is
//! a method on [`RepoObject`]: where the bootstrap Job runs, which namespace the
//! metrics and Maintenance match on, how the launch verifies credentials, where
//! discovered Snapshots are placed. Each kind implements it exactly once, next to
//! its own reconciler (`crate::repository` / `crate::cluster_repository`), so a
//! third repository kind cannot compile until it answers every one of them.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::{Api, Resource, ResourceExt};

use kopiur_api::common::{
    CatalogBounds, CreateBehavior, DeletionProtectionSpec, MoverDefaults, NamespaceDeletePolicy,
    RepositoryKind, RepositoryRef,
};
use kopiur_api::maintenance::RepositoryMaintenanceSpec;
use kopiur_api::repository::{
    AnyRepository, BootstrapSpec, RepositoryHealthSpec, RepositoryParameters,
};

use crate::catalog;
use crate::context::Context;
use crate::error::Result;

/// How a bootstrap launch verifies the credential Secret(s) its mover loads via
/// `envFrom` — the one launch step whose divergence between the kinds is
/// legitimate (arbiter verdict CTL-C-1), so it is a typed, exhaustively-matched
/// choice rather than a hidden branch. Both run BEFORE the mover identity is
/// minted, so a bootstrap that is going to fail on a missing Secret creates no
/// ServiceAccount or RoleBinding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CredsStep {
    /// A namespaced `Repository`: `io::resolve_mover_creds` under the
    /// `<name>-bootstrap` prefix (`io::CredsPrefix::bootstrap`). Beyond the
    /// presence check it REAPS stale
    /// projected `<name>-bootstrap-creds-N` copies left in the repository's own
    /// namespace by earlier operator versions — copies that can only exist there.
    ResolveAndReapPrefix,
    /// A `ClusterRepository`: `io::ensure_creds_present` in the Job namespace — a
    /// presence check only. That namespace never held projected copies, so there
    /// is nothing to reap.
    PresenceOnly,
}

/// One repository CR as the shared lifecycle sees it: typed accessors for the
/// spec/status fields the two kinds share (beyond what [`AnyRepository`] already
/// offers) plus every per-kind scope hook. See the module docs.
pub(crate) trait RepoObject:
    Resource<DynamicType = ()>
    + crate::metrics::Owned
    + Clone
    + std::fmt::Debug
    + serde::de::DeserializeOwned
    + serde::Serialize
    + Send
    + Sync
    + 'static
{
    /// Which repository CRD this is.
    const KIND: RepositoryKind;
    /// The kind string metrics, events, owner references and messages use.
    const KIND_STR: &'static str;
    /// The label naming this repository on its bootstrap Job.
    const OWNER_LABEL: &'static str;
    /// The launch's credential step (see [`CredsStep`]).
    const CREDS_STEP: CredsStep;

    /// The borrowed two-kind view (shared spec/status accessors).
    fn any(&self) -> AnyRepository<'_>;
    /// `status` as JSON — the `current` side of a guarded status write.
    fn status_json(&self) -> Option<serde_json::Value>;

    /// `spec.create`.
    fn spec_create(&self) -> Option<&CreateBehavior>;
    /// `spec.catalog`.
    fn spec_catalog(&self) -> Option<&CatalogBounds>;
    /// `spec.health`.
    fn spec_health(&self) -> Option<&RepositoryHealthSpec>;
    /// `spec.bootstrap`.
    fn spec_bootstrap(&self) -> Option<&BootstrapSpec>;
    /// `spec.maintenance`.
    fn spec_maintenance(&self) -> Option<&RepositoryMaintenanceSpec>;
    /// `spec.moverDefaults`.
    fn spec_mover_defaults(&self) -> Option<&MoverDefaults>;
    /// `spec.parameters`.
    fn spec_parameters(&self) -> Option<&RepositoryParameters>;
    /// `spec.deletionProtection`.
    fn spec_deletion_protection(&self) -> Option<&DeletionProtectionSpec>;
    /// `spec.onNamespaceDelete`.
    fn spec_on_namespace_delete(&self) -> NamespaceDeletePolicy;
    /// `status.lastReverifyAt`.
    fn status_last_reverify_at(&self) -> Option<&str>;

    /// The `Api` this object's status is written through.
    fn api(&self, client: &kube::Client) -> Api<Self>;
    /// The namespace the bootstrap Job, its result ConfigMap and the in-process
    /// arm's credential Secret live in: the repository's own namespace, or —
    /// cluster-scoped — the credential reference's namespace, else the operator's.
    fn job_namespace(&self, ctx: &Context) -> Result<String>;
    /// Where a seed reference with no namespace resolves its source repository.
    fn seed_source_default_ns(&self, ctx: &Context, job_ns: &str) -> String;
    /// The namespace the managed `Maintenance` is placed in (`None` lets
    /// `io::ensure_maintenance` surface its actionable unresolved condition).
    fn maintenance_placement(&self, ctx: &Context) -> Option<String>;
    /// This repository as the catalog scan's owner.
    fn scan_owner<'a>(&'a self, name: &'a str) -> catalog::ScanOwner<'a>;
    /// Where the catalog scan places discovered Snapshots.
    fn placement(&self) -> catalog::Placement<'_>;
    /// Kind-only status fields written alongside every `Ready` patch
    /// (`ClusterRepository.status.allowedNamespaceCount`). Empty when none.
    fn extra_status(&self) -> serde_json::Map<String, serde_json::Value>;

    // --- shared, derived -------------------------------------------------

    /// The repository's namespace — `None` for a cluster-scoped one. The value
    /// every "referrer namespace" / "match namespace" argument takes.
    fn referrer_ns(&self) -> Option<&str> {
        self.any().namespace()
    }

    /// The `namespace` metric label: own namespace, or `""` cluster-scoped.
    fn metric_ns(&self) -> &str {
        self.referrer_ns().unwrap_or_default()
    }

    /// The currently-observed status conditions (empty when no status).
    fn conditions(&self) -> Vec<Condition> {
        self.any().conditions().to_vec()
    }

    /// `status.uniqueId` as it is written, or `None` when this repository was never
    /// set up ([`AnyRepository::observed_id`]). For what is compared or shown as text,
    /// like the re-initialize ack; anything that asks which repository it is matches on
    /// the [`ObservedRepositoryId`](kopiur_api::repository::ObservedRepositoryId).
    fn pinned_unique_id(&self) -> Option<String> {
        self.any().observed_id().map(|id| id.to_string())
    }

    /// A metadata annotation's value, if set.
    fn annotation(&self, key: &str) -> Option<&str> {
        self.meta()
            .annotations
            .as_ref()?
            .get(key)
            .map(String::as_str)
    }

    /// `status.catalog.lastRefreshAt` from the cached object (the refresh-due gate).
    fn last_refresh_at(&self) -> Option<&str> {
        self.any()
            .catalog()
            .and_then(|c| c.last_refresh_at.as_deref())
    }

    /// The live `catalog-scan-requested-at` annotation value (opaque token; the
    /// writer is the policy reconciler, M6). `None` when never requested.
    fn scan_requested_token(&self) -> Option<&str> {
        self.annotation(crate::consts::CATALOG_SCAN_REQUESTED_ANNOTATION)
    }

    /// `status.catalog.scanRequestHonored` — the token last retired by a
    /// completed scan (equality-compared against the live annotation).
    fn scan_requested_honored(&self) -> Option<&str> {
        self.any()
            .catalog()
            .and_then(|c| c.scan_request_honored.as_deref())
    }

    /// `status.catalog.scanRequestAttemptAt` — rate-limits how often a pending
    /// token may (re-)launch a bootstrap/scan attempt.
    fn scan_requested_attempt_at(&self) -> Option<&str> {
        self.any()
            .catalog()
            .and_then(|c| c.scan_request_attempt_at.as_deref())
    }

    /// The `reverify-requested` annotation a `Snapshot` nudges this repository with.
    fn reverify_token(&self) -> Option<&str> {
        self.annotation(crate::consts::REVERIFY_REQUESTED_ANNOTATION)
    }

    /// The raw `allow-mass-deletion` annotation value, if any.
    fn mass_deletion_ack_raw(&self) -> Option<&str> {
        self.annotation(crate::consts::ALLOW_MASS_DELETION_ANNOTATION)
    }

    /// The raw `allow-reinitialize` annotation value, if any (issue #435).
    /// Validity — it must equal the pinned `status.uniqueId` — is decided by
    /// [`crate::health::create_gate`], never here.
    fn reinit_ack_raw(&self) -> Option<&str> {
        self.annotation(crate::consts::ALLOW_REINITIALIZE_ANNOTATION)
    }

    /// This repository as a [`RepositoryRef`], matching how consumers PIN it
    /// (own namespace populated for a namespaced one, none cluster-scoped), so
    /// the mass-deletion condition's `repo_key` lines up with the deletion
    /// path's per-repo count.
    fn repository_ref(&self) -> RepositoryRef {
        RepositoryRef {
            kind: Self::KIND,
            name: self.name_any(),
            namespace: self.referrer_ns().map(str::to_string),
        }
    }
}
