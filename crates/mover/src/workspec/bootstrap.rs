//! Repository bootstrap payloads: [`BootstrapRepositoryOp`], its create block,
//! and the create-time [`CreateOptionsSpec`].

use serde::{Deserialize, Serialize};

use super::{BlobRetentionSpec, EpochParametersSpec, RepositoryAccess, RestampPolicy, SeedOpSpec};

/// WHY [`BootstrapRepositoryOp::auto_create`] is `false`, when it is (issue
/// #435). The controller resolves it from `kopiur_controller::health::CreateGate`;
/// the mover uses it to pick between two very different decline messages for the
/// same observable state ("connect says NotFound and the backend is empty").
///
/// Closed enum — a new blocking reason cannot compile until the mover's decline
/// arm decides what to say about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CreateBlock {
    /// `spec.create.enabled` is `false`: this backend just needs initializing and
    /// the user only has to opt in. The pre-#435 message.
    SpecDisabled,
    /// The spec DID opt in, but this repository has been `Ready` before (a pinned
    /// `status.uniqueId`) and no `allow-reinitialize` ack matches it. Telling
    /// this user to "set spec.create.enabled: true" is wrong — it already is —
    /// and hides the real question: the backend was wiped, and re-creating
    /// discards the history the old repository held.
    // `rename_all` on the enum renames the VARIANTS; a struct variant's fields
    // need their own attribute, or this rides the wire as `also_spec_disabled`
    // while every other field in the work spec is camelCase.
    #[serde(rename_all = "camelCase")]
    OnceReadyPinned {
        /// `spec.create.enabled` is ALSO false, so the message must name both
        /// fixes at once rather than handing out a two-step diagnosis.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        also_spec_disabled: bool,
    },
}

/// Payload for a repository-bootstrap run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapRepositoryOp {
    /// Create the repository when connect fails AND the backend is reachable
    /// with valid credentials (mirrors `Repository.spec.create.enabled`). The
    /// connect-first ordering means an existing repo is always adopted, never
    /// recreated; create is gated so a wrong password / locked repo is surfaced
    /// instead of silently spawning a second repository.
    #[serde(default)]
    pub auto_create: bool,
    /// WHY `auto_create` is `false`, when it is (issue #435). `None` on an
    /// `auto_create: true` op — and on work specs written by a controller older
    /// than #435, where the mover falls back to the historical
    /// [`CreateBlock::SpecDisabled`] reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_block: Option<CreateBlock>,
    /// The controller's pinned `status.uniqueId`, carried so the mover's
    /// re-initialize hint can name the exact annotation value the user must
    /// apply. Set only alongside [`CreateBlock::OnceReadyPinned`]; absent
    /// otherwise and on pre-#435 work specs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_unique_id: Option<String>,
    /// `auto_create` is `true` ONLY because a valid, armed `allow-reinitialize`
    /// ack is present (review wave 2, finding 1b). The mover folds the pair into
    /// [`crate::bootstrap::CreateGrant::ReinitAck`], whose create arm additionally
    /// requires kopia's "repository not initialized" on the connect's stderr —
    /// so an ack left in a GitOps manifest can never turn an unbound mount or a
    /// wrong prefix (both a plain `NotFound`) into a freshly created, re-pinned
    /// repository. `false` on every ordinary bootstrap and on work specs written
    /// by an older controller, where it reads as the plain first-bootstrap grant.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub create_via_reinit_ack: bool,
    /// The stable kopia maintenance owner (`user@hostname`, derived from the
    /// managed lease — `kopiur_api::maintenance::kopia_owner_for_lease`) to
    /// stamp on a repository this bootstrap CREATES. Adopted repositories are
    /// never re-stamped (their existing owner is meaningful; takeoverPolicy
    /// governs). Absent on old work specs (serde default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance_owner: Option<String>,
    /// Run `snapshot list` and return the entries so the controller can
    /// materialize `origin: discovered` Snapshot CRs. The snapshot *count* is
    /// always reported; the entries are only returned when this is set. BOTH
    /// repository kinds set it — a `ClusterRepository`'s discovered snapshots
    /// are placed per identity hostname by the controller's catalog pass, which
    /// needs the same entries a namespaced `Repository` does.
    #[serde(default)]
    pub scan_catalog: bool,
    /// This launch is a backend HEALTH PROBE of an already-Ready repository
    /// with no catalog work due (#414): skip the `kopia snapshot list` catalog
    /// step — the O(snapshots) part of a bootstrap a probe doesn't need — and
    /// report `snapshot_count: None` so the controller leaves the prior
    /// catalog/stats untouched. Everything else still runs: connect (the
    /// actual health signal), the stale-maintenance-owner self-heal,
    /// `set-parameters` drift correction, `repository status`, and the cheap
    /// `index list` (which feeds `IndexBlobHealth` — the early warning this
    /// mode exists to keep fresh). Absent on old work specs (serde default) —
    /// old movers ignore it and simply do the full run.
    #[serde(default)]
    pub probe_only: bool,
    /// Create-time-fixed repository format knobs honored only when this bootstrap
    /// actually *creates* the repository (`auto_create` + connect-miss). The
    /// controller resolves these from `Repository.spec.create.{encryption,splitter,
    /// hash,ecc}` (ADR-0005 §13(a)); they're immutable post-create (§7).
    #[serde(default, skip_serializing_if = "CreateOptionsSpec::is_empty")]
    pub create_options: CreateOptionsSpec,
    /// MUTABLE repository parameters from `Repository.spec.parameters.epoch` (#258),
    /// re-applied on drift on every bootstrap — including a connect-to-existing, which is
    /// the whole point. The sibling of `create_options` and its opposite: those are
    /// create-time-fixed, these are the ones you can still change.
    ///
    /// Empty for a `mode: ReadOnly` repository — the controller does not send them, because
    /// `set-parameters` hard-errors on a read-only connection.
    #[serde(default, skip_serializing_if = "EpochParametersSpec::is_empty")]
    pub epoch_parameters: EpochParametersSpec,
    /// Object-lock blob retention (#332), applied through the same `set-parameters` call as
    /// `epoch_parameters`.
    ///
    /// An `Option`, NOT an `is_empty()` sentinel like its sibling above — see
    /// [`BlobRetentionSpec`] for why. `None` means "leave the repository's retention alone";
    /// disabling is the explicit `Some(mode: "none")`. Also `None` for a `mode: ReadOnly`
    /// repository, for the same reason `epoch_parameters` is empty there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_retention: Option<BlobRetentionSpec>,
    /// This cluster's `identityDefaults.cluster` (multi-cluster shared repo),
    /// carried ONLY when the controller determined cluster identity is on AND the
    /// effective `catalog.foreignSnapshots` policy is `Ignore` — never under
    /// `Fallback` (those entries must still come back so the controller can
    /// materialize them into `catalog.fallbackNamespace`). When set, the mover
    /// drops listing entries whose hostname classifies
    /// [`kopiur_api::HostClass::ForeignCluster`] against it BEFORE
    /// [`crate::bootstrap::MAX_RETURNED_SNAPSHOTS`] is applied (see
    /// [`crate::bootstrap::apply_foreign_prefilter`]); absent on old work specs
    /// (serde default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_foreign_prefilter_cluster: Option<String>,
    /// How aggressively the connect-to-existing self-heal (see
    /// [`maintenance_restamp_target`](super::maintenance_restamp_target)) may re-stamp a stale maintenance owner.
    /// Defaults to [`RestampPolicy::AnyStale`] (the pre-M6 behavior) so old
    /// work-spec JSON decodes unchanged.
    #[serde(default)]
    pub restamp_policy: RestampPolicy,
    /// Pre-derived kopia OWNER strings (`kopia_owner_for_lease(alias_lease)`,
    /// not raw lease strings) for this repository's recognized legacy leases
    /// (M6 migration path — see
    /// [`kopiur_api::maintenance::Ownership::owner_aliases`]). Consulted by
    /// [`maintenance_restamp_target`](super::maintenance_restamp_target) under [`RestampPolicy::OwnFormatsOnly`].
    /// Absent on old work specs (serde default).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub maintenance_owner_aliases: Vec<String>,
    /// Connect with `--readonly` (`kopia repository connect --readonly`)
    /// instead of the normal read-write connect. Set ONLY for the bootstrap of
    /// a `mode: ReadOnly` repository (M6): bootstrap is a connect/scan probe,
    /// and read-write-connecting a consumer repo is exactly what let it clobber
    /// the primary's maintenance owner (the bug this field fixes). Never set
    /// for restore/delete movers, which legitimately write pins. Absent on old
    /// work specs (serde default ⇒ `false`, the pre-M6 behavior).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// Initialize this repository from an existing replica when — and only when —
    /// the first connect reports the backend UNINITIALIZED (`Repository.spec.seed`,
    /// issue #380). The controller arms this only while `status.uniqueId` is unset,
    /// so a standing `spec.seed` on an already-bootstrapped repository is a no-op.
    ///
    /// Presence is also the **mover-skew acknowledgment token**: when this is set,
    /// the controller accepts a successful [`crate::bootstrap::BootstrapResult`]
    /// only if it carries a [`crate::bootstrap::SeedOutcome`]. An older mover image
    /// would silently drop this unknown field, fall into the create fallback and
    /// report a `Ready` but EMPTY repository — reintroducing the data-loss shape
    /// #380 exists to prevent. Absent on old work specs (serde default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<SeedOpSpec>,
    /// **Test-only** override of [`crate::bootstrap::MAX_RETURNED_SNAPSHOTS`]
    /// (issue #476), so e2e can exercise a capped catalog window with a handful
    /// of snapshots instead of a thousand. Set ONLY by the controller's hidden
    /// e2e env; `None` (every production work spec, and every old one) keeps
    /// the default cap. The mover clamps it to at least 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_returned_snapshots: Option<u32>,
}

impl BootstrapRepositoryOp {
    /// How the bootstrap connects: `--readonly` for a `mode: ReadOnly`
    /// repository ([`Self::read_only`]), read-write otherwise. Its volume stays
    /// writable either way — the harmless direction (see [`RepositoryAccess`]).
    pub fn repository_access(&self) -> RepositoryAccess {
        if self.read_only {
            RepositoryAccess::ReadOnly
        } else {
            RepositoryAccess::ReadWrite
        }
    }

    /// The first setting here that needs the repository's storage, as the work spec
    /// spells it, or `None` when a kopia server can do everything this op asks for.
    ///
    /// Every field is named here, so a new one has to decide.
    pub fn storage_setting(&self) -> Option<&'static str> {
        let BootstrapRepositoryOp {
            auto_create,
            create_via_reinit_ack,
            create_options,
            maintenance_owner,
            epoch_parameters,
            blob_retention,
            seed,
            // These only qualify one of the above, and say nothing without it.
            create_block: _,
            pinned_unique_id: _,
            restamp_policy: _,
            maintenance_owner_aliases: _,
            // These are about reading.
            scan_catalog: _,
            probe_only: _,
            catalog_foreign_prefilter_cluster: _,
            read_only: _,
            max_returned_snapshots: _,
        } = self;
        [
            (*auto_create, "autoCreate"),
            (*create_via_reinit_ack, "createViaReinitAck"),
            (!create_options.is_empty(), "createOptions"),
            (maintenance_owner.is_some(), "maintenanceOwner"),
            (!epoch_parameters.is_empty(), "epochParameters"),
            (blob_retention.is_some(), "blobRetention"),
            (seed.is_some(), "seed"),
        ]
        .into_iter()
        .find_map(|(set, name)| set.then_some(name))
    }

    /// The kopia client's [`CreateOptions`](kopiur_kopia::CreateOptions) for the
    /// create-time format knobs carried here.
    pub fn create_options(&self) -> kopiur_kopia::CreateOptions {
        self.create_options.to_kopia()
    }
}

/// Serializable mirror of [`kopiur_kopia::CreateOptions`] for the work spec (the
/// kopia client's type isn't serde). The controller fills it from the Repository's
/// `create.{encryption,splitter,hash,ecc}`; the mover converts back. ADR-0005 §13(a).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateOptionsSpec {
    /// `--encryption` algorithm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption: Option<String>,
    /// `--object-splitter` algorithm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub splitter: Option<String>,
    /// `--block-hash` algorithm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// `--ecc` Reed-Solomon algorithm. ADR-0005 §13(a).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ecc: Option<String>,
    /// `--ecc-overhead-percent`. ADR-0005 §13(a).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ecc_overhead_percent: Option<i64>,
}

impl CreateOptionsSpec {
    /// Resolve a [`CreateOptionsSpec`] from a repository's `create` behavior
    /// (ADR-0005 §13(a)). `None`/absent ⇒ an empty spec. The single mapping the
    /// controller uses so `create.{encryption,splitter,hash,ecc}` reach the
    /// bootstrap mover's `kopia repository create`.
    pub fn from_create(create: Option<&kopiur_api::common::CreateBehavior>) -> CreateOptionsSpec {
        match create {
            Some(c) => CreateOptionsSpec {
                encryption: c.encryption.clone(),
                splitter: c.splitter.clone(),
                hash: c.hash.clone(),
                ecc: c.ecc.as_ref().and_then(|e| e.algorithm.clone()),
                ecc_overhead_percent: c.ecc.as_ref().and_then(|e| e.overhead_percent),
            },
            None => CreateOptionsSpec::default(),
        }
    }
}

impl CreateOptionsSpec {
    /// Whether every field is unset (so it's elided from the wire entirely).
    pub fn is_empty(&self) -> bool {
        self.encryption.is_none()
            && self.splitter.is_none()
            && self.hash.is_none()
            && self.ecc.is_none()
            && self.ecc_overhead_percent.is_none()
    }

    /// Convert to the kopia client's [`CreateOptions`](kopiur_kopia::CreateOptions).
    pub fn to_kopia(&self) -> kopiur_kopia::CreateOptions {
        kopiur_kopia::CreateOptions {
            encryption: self.encryption.clone(),
            splitter: self.splitter.clone(),
            hash: self.hash.clone(),
            ecc: self.ecc.clone(),
            ecc_overhead_percent: self.ecc_overhead_percent,
        }
    }
}
