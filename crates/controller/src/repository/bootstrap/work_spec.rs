//! The bootstrap mover work spec, once for both repository kinds. Pure.

use kopiur_api::backend::Backend;
use kopiur_api::common::{ForeignSnapshots, RepositoryKind, RepositoryMode};
use kopiur_mover::workspec::{
    BootstrapRepositoryOp, MoverOptions, MoverWorkSpec, Operation, ResolvedIdentity, TargetRef,
};

use super::{blob_retention_for, epoch_parameters_for};
use crate::consts::API_VERSION;
use crate::error::Result;
use crate::io;
use crate::snapshot::backend_to_repository_connect;

/// Everything [`bootstrap_work_spec`] needs, named — resolved by the async
/// launch so the builder stays pure.
pub(crate) struct BootstrapWorkSpecInputs<'a> {
    /// Which repository kind is bootstrapping (picks the lease owner format,
    /// the sentinel identity hostname and the target kind).
    pub kind: RepositoryKind,
    /// The repository CR's name.
    pub name: &'a str,
    /// Where the Job runs: the repository's own namespace, or the credential
    /// Secret's namespace for a cluster-scoped one.
    pub job_ns: &'a str,
    /// The create permission the launch resolved (`health::effective_create`).
    pub auto_create: bool,
    /// #435: WHY `auto_create` is false, when it is, plus the pinned
    /// `status.uniqueId` the re-initialize hint has to name. Resolved from
    /// `health::CreateGate` so the Job path and the in-process path can never
    /// disagree about which decline message a given gate produces.
    pub create_block: Option<kopiur_mover::workspec::CreateBlock>,
    /// The pinned `status.uniqueId`, if any.
    pub pinned_unique_id: Option<String>,
    /// Wave 2, finding 1b: `auto_create` holds only because of an armed ack, so
    /// the mover narrows its create arm to a proven-empty backend.
    pub create_via_reinit_ack: bool,
    /// #414: this launch is a pure health probe (probe-style, no catalog work
    /// due) — the mover skips the `kopia snapshot list` catalog step and
    /// reports `snapshot_count: None`, decoupling probe cost from catalog size.
    pub probe_only: bool,
    /// `spec.create` (create-time format knobs).
    pub create: Option<&'a kopiur_api::common::CreateBehavior>,
    /// The cap for every connection this bootstrap opens to THIS repository,
    /// resolved by the caller through `repo_seed::seed_bootstrap_throttle`: the
    /// repository's own `moverDefaults.throttle`, plus — while a seed is armed —
    /// `spec.seed.migrate.throttle.destination` over it, field by field.
    pub throttle: kopiur_mover::workspec::ThrottleSpec,
    /// `identityDefaults.cluster`.
    pub cluster: Option<&'a str>,
    /// The effective `catalog.foreignSnapshots`.
    pub foreign: ForeignSnapshots,
    /// `spec.mode` is `ReadOnly`.
    pub read_only: bool,
    /// Whether the operator runs this repository's maintenance
    /// ([`AnyRepository::maintenance_enabled`](kopiur_api::repository::AnyRepository::maintenance_enabled)).
    pub maintenance_enabled: bool,
    /// An externally-authored `Maintenance` already covers this repository.
    pub foreign_maintenance: bool,
    /// `spec.parameters`.
    pub parameters: Option<&'a kopiur_api::repository::RepositoryParameters>,
    /// Resolved by the async caller (`io::resolve_backend_ca`) so this builder
    /// stays pure; the backend's `tls.caBundleRef` PEM content, if declared.
    pub ca_bundle_pem: Option<String>,
    /// #380: the seed payload the arming pass resolved, or `None` for every
    /// ordinary bootstrap. Resolved by the async caller for the same reason as
    /// the CA bundle above — a migrate seed has to read its source repository CR.
    pub seed: Option<kopiur_mover::workspec::SeedOpSpec>,
}

/// Build the bootstrap work spec. Identity is a sentinel (bootstrap
/// connects/creates the repo, it does not snapshot under any identity): user
/// `kopiur-bootstrap`, hostname the repository's namespace — or, for a
/// cluster-scoped repository, which has none, its name. The mover always
/// returns the snapshot list (`scanCatalog: true`) for discovered-Snapshot
/// materialization.
///
/// `cluster`/`foreign` (`identityDefaults.cluster` / the effective
/// `catalog.foreignSnapshots`) drive `catalog_foreign_prefilter_cluster`: the
/// mover pre-filters `ForeignCluster`-classified entries BEFORE its own
/// materialization cap only when cluster identity is actually on AND the
/// effective policy is `Ignore` — under `Fallback` those entries must still come
/// back so the catalog scan's placement pass can count them (a namespaced
/// Repository has no `fallbackNamespace`, so `decide_namespace_placement` always
/// resolves a `Fallback`-classified foreign entry to `ForeignIgnored` too, but
/// the count still needs the entry present).
///
/// `read_only`/`maintenance_enabled`/`foreign_maintenance` (M6) drive the
/// maintenance-owner plan via [`io::bootstrap_maintenance_owner_plan`]: the
/// mover restamps a stale owner on EVERY connect-to-existing, not just create
/// (see `maintenance_restamp_target`), so `maintenance_owner: None` is the only
/// way to mean "never stamp/restamp at all" — used for a ReadOnly repo (fixes
/// the consumer-clobbers-the-primary's-owner bug), a deliberate
/// `spec.maintenance.enabled: false`, or a repository an externally-authored
/// Maintenance already covers.
pub(crate) fn bootstrap_work_spec(
    backend: &Backend,
    inputs: BootstrapWorkSpecInputs<'_>,
) -> Result<MoverWorkSpec> {
    let BootstrapWorkSpecInputs {
        kind,
        name,
        job_ns,
        auto_create,
        create_block,
        pinned_unique_id,
        create_via_reinit_ack,
        probe_only,
        create,
        throttle,
        cluster,
        foreign,
        read_only,
        maintenance_enabled,
        foreign_maintenance,
        parameters,
        ca_bundle_pem,
        seed,
    } = inputs;
    let cluster_mode = cluster.is_some_and(|c| !c.is_empty());
    let prefilter_cluster = (cluster_mode && matches!(foreign, ForeignSnapshots::Ignore))
        .then(|| cluster.unwrap_or_default().to_string());
    let cluster_ref = cluster.filter(|c| !c.is_empty());
    let (maintenance_owner, restamp_policy, maintenance_owner_aliases) =
        io::bootstrap_maintenance_owner_plan(
            kind,
            job_ns,
            name,
            cluster_ref,
            read_only || !maintenance_enabled || foreign_maintenance,
        );
    // `read_only` is the caller's `spec.mode`, already reduced to a flag.
    let mode = if read_only {
        RepositoryMode::ReadOnly
    } else {
        RepositoryMode::ReadWrite
    };
    // The sentinel identity hostname and the target kind, per kind.
    let (hostname, target_kind) = match kind {
        RepositoryKind::Repository => (job_ns, "Repository"),
        RepositoryKind::ClusterRepository => (name, "ClusterRepository"),
    };
    Ok(MoverWorkSpec {
        version: 1,
        operation: Operation::BootstrapRepository(BootstrapRepositoryOp {
            auto_create,
            create_block,
            pinned_unique_id,
            create_via_reinit_ack,
            scan_catalog: true,
            probe_only,
            // Create-time format knobs (encryption/splitter/hash/ECC) honored only
            // when the bootstrap creates the repo (ADR-0005 §13(a)).
            create_options: kopiur_mover::workspec::CreateOptionsSpec::from_create(create),
            // MUTABLE parameters (#258) — the opposite of create_options: re-applied on
            // drift on every bootstrap, including a connect-to-existing. Never sent for a
            // ReadOnly repository: `set-parameters` rewrites the format blob and kopia
            // hard-errors on a read-only connection. (Admission rejects that pairing too;
            // this is the belt to its braces, and the same hazard shape as the
            // consumer-clobbers-the-primary's-maintenance-owner bug M6 fixed.)
            epoch_parameters: epoch_parameters_for(read_only, parameters),
            blob_retention: blob_retention_for(read_only, parameters),
            // Stamped on CREATE unconditionally (elsewhere) AND re-stamped on
            // every connect-to-existing when stale (`maintenance_restamp_target`);
            // `None` means neither ever happens — see the doc above.
            maintenance_owner,
            catalog_foreign_prefilter_cluster: prefilter_cluster,
            restamp_policy,
            maintenance_owner_aliases,
            read_only,
            // #380: armed ONLY on a repository that has never been
            // initialized. `None` is every other bootstrap — a connect, or a
            // fallback create when enabled — byte-identical to pre-#380.
            //
            // A ReadOnly repository can never carry one: admission refuses
            // `spec.seed` with `mode: ReadOnly` (a read-only repository refuses
            // every write, so the seed could never complete), and the caller's
            // `seed_armed` is the only source of this value.
            seed,
            max_returned_snapshots: None,
        }),
        identity: ResolvedIdentity {
            username: "kopiur-bootstrap".to_string(),
            hostname: hostname.to_string(),
            source_path: String::new(),
        },
        repository: backend_to_repository_connect(backend, mode, ca_bundle_pem)?,
        target_ref: TargetRef {
            api_version: API_VERSION.to_string(),
            kind: target_kind.to_string(),
            name: name.to_string(),
            namespace: job_ns.to_string(),
            // Bootstrap writes the top-level status, never a claim entry (#443).
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        // Bootstrap is a connect/create probe, not a data run: kopia defaults.
        cache: Default::default(),
        // Apply the repo throttle on the bootstrap connection too (§13(e)) —
        // and, on a seeding bootstrap, on the seed's own local connect, which
        // is the only cap `kopia snapshot migrate` can honor on the write side.
        throttle,
    })
}
