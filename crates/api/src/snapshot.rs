//! The `Snapshot` CRD — a single kopia snapshot as a Kubernetes object.
//! ADR-0001 §3.4, ADR-0003 §4.5.
//!
//! Origins (canonical value lives in `status.origin`):
//! - `scheduled` — created by a `SnapshotSchedule`; spec carries `policyRef`.
//! - `manual`    — created by `kubectl create` / external automation; spec carries `policyRef`.
//! - `discovered`— materialized by the catalog scan; spec is empty/absent.
//! - `adopted`   — a discovered row re-attached to a live `SnapshotPolicy`.
//! - `replicated`— a dest-side copy CR minted by a `SnapshotReplication` run;
//!   spec carries `repository` (the destination pin) and no `policyRef`.

use crate::common::{
    CredentialProjection, DeletionPolicy, FailurePolicy, MoverSpec, PolicyRef, RepositoryRef,
    ResolvedIdentity, ScheduleDeletePolicy,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A single kopia snapshot represented as a Kubernetes object.
#[derive(CustomResource, Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[kube(
    group = "kopiur.home-operations.com",
    version = "v1alpha1",
    kind = "Snapshot",
    namespaced,
    status = "SnapshotStatus",
    shortname = "kopiasnap",
    category = "kopiur",
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"Origin","type":"string","jsonPath":".status.origin"}"#,
    printcolumn = r#"{"name":"Snapshot","type":"string","jsonPath":".status.snapshot.kopiaSnapshotID"}"#,
    // The PVC this run covers. Blank for a single-source policy (the recipe's
    // one source IS the answer); populated for every child of a `pvcSelector`
    // expansion, where a bare `kubectl get snapshots` would otherwise show N
    // rows with the same policy and no way to tell them apart.
    printcolumn = r#"{"name":"Source","type":"string","jsonPath":".spec.source.target.pvc.name"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotSpec {
    /// The `SnapshotPolicy` recipe to run; absent for `discovered` backups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_ref: Option<PolicyRef>,
    /// The ONE repository this `Snapshot` targets, pinned by value at mint
    /// time. Stamped by a multi-repository `SnapshotPolicy` fan-out (each child
    /// covers exactly one member of the policy's repository set) and by
    /// `SnapshotReplication` copy CRs (the destination repository). Absent for
    /// the legacy single-repository case, where the policy's own
    /// `spec.repository` (or, for catalog rows, the owning repository CR) is
    /// the answer — an absent pin resolves exactly as before this field
    /// existed, so pre-feature `Snapshot`s are untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<RepositoryRef>,
    /// The ONE concrete source this `Snapshot` covers, when `policyRef` names a
    /// recipe whose `sources[]` expands to many — i.e. a
    /// [`pvcSelector`](crate::snapshot_policy::PvcSelector).
    ///
    /// Stamped by whoever minted the CR: a `SnapshotSchedule` fire, or
    /// `kubectl kopiur snapshot now`. Absent for the ordinary single-source
    /// case, where the policy's own `sources[0]` is the target.
    ///
    /// Absent against a *selector* policy is refused rather than guessed. The
    /// operator must never pick a PVC on the user's behalf: silently backing up
    /// one arbitrary volume out of N looks exactly like success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SnapshotSourceRef>,
    /// Free-form tags attached to the kopia snapshot manifest itself
    /// (`snapshot create --tags`), e.g. `reason: pre-upgrade` — durable in the
    /// repository, independent of this CR. Keys must be non-empty, colon-free
    /// (kopia splits on the first colon), and must not start with the reserved
    /// `kopiur` prefix; at most 10 tags, keys ≤ 63 bytes, values ≤ 256 bytes
    /// (webhook-enforced).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<BTreeMap<String, String>>,
    /// Mover Job retry and deadline limits for this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_policy: Option<FailurePolicy>,
    /// What happens to the kopia snapshot when this CR is deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_policy: Option<DeletionPolicy>,
    /// What the schedule-deletion cascade does to this Snapshot: consulted by the
    /// finalizer ONLY when the deletion is external (not an operator prune) and the
    /// owning `SnapshotSchedule` is gone or replaced (ownerRef UID mismatch).
    /// `Retain` downgrades an effective `Delete` so the kopia snapshot survives;
    /// `Delete` lets the Snapshot's own `deletionPolicy` cascade. Stamped at
    /// creation from the schedule's `spec.deletion.onScheduleDelete`; absent
    /// (pre-upgrade Snapshots, manual/discovered Snapshots) resolves to `Retain`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_schedule_delete: Option<ScheduleDeletePolicy>,
    /// Exempt this snapshot from GFS retention.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pin: bool,
    /// Free-form text recorded on the kopia snapshot manifest
    /// (`snapshot create --description`). Per-invocation by nature —
    /// scheduled/discovered `Snapshot`s never set this (no templated
    /// descriptions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 1024))]
    pub description: Option<String>,
    /// Per-run mover overrides for THIS snapshot's Job (resources, cache budgets,
    /// `securityContext`, `privilegedMode`, `ttlSecondsAfterFinished`).
    ///
    /// Layered field-wise as `repository.moverDefaults < policyRef's mover <
    /// this mover` — the highest layer that sets a field wins, and a field you
    /// omit falls through, so a partial override here can only adjust what it
    /// names. This exists so an ad-hoc one-shot (`kubectl create` before a risky
    /// change, a debug run that needs more memory or a different UID) does not
    /// require editing the shared, GitOps-managed `SnapshotPolicy` that every
    /// scheduled run also uses.
    ///
    /// Two deliberate exclusions:
    ///
    /// * `mover.cache` here is **run-scoped only**. It sets this run's kopia cache
    ///   budgets (`--content-cache-size-mb`/`--metadata-cache-size-mb`) and, when
    ///   the cache is `Ephemeral`, that Job's cache-volume `capacity` and
    ///   `storageClassName` — a generic ephemeral volume bound to this pod and
    ///   GC'd with it. What it cannot touch is anything **shared**: `cache.mode`
    ///   is policy-owned (a per-run `mode: Persistent` never mints the shared
    ///   PVC), and under `mode: Persistent` the PVC's own `capacity`/
    ///   `storageClassName` come from the policy alone, because that claim is
    ///   named per-POLICY and every sibling `Snapshot` depends on it.
    ///
    /// * `inheritSecurityContextFrom.snapshot` is restore-only and rejected here,
    ///   exactly as on `SnapshotPolicy`: a backup's identity comes from the live
    ///   workload; it is the run that *records* an identity.
    ///
    /// An elevated mover assembled here is gated by the namespace's
    /// `privileged-movers` opt-in just like a policy-level one — the gate runs on
    /// the merged result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mover: Option<MoverSpec>,
}

/// Which source of the referenced `SnapshotPolicy` this `Snapshot` covers, and
/// what that source resolved to at expansion time.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotSourceRef {
    /// Zero-based index into `policyRef`'s `spec.sources` this child expanded
    /// from.
    ///
    /// Pins WHICH source's knobs (`readOnly`, `sourcePathOverride`,
    /// `sourcePathStrategy`, `acknowledgeLiveMutation`) govern this run, so a
    /// policy carrying several sources stays unambiguous. An index that is out
    /// of range at reconcile time — the policy shrank mid-run — is a named
    /// terminal failure, never a silent fallback to `sources[0]`.
    pub source_index: u32,
    /// What the expansion resolved to.
    pub target: SnapshotSourceTarget,
    /// The consistency group this child belongs to, present only when the
    /// policy asked for one (`groupBy: VolumeGroupSnapshot`) AND the expansion
    /// produced more than one member in this namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<SnapshotSourceGroup>,
}

/// The resolved target of one expanded source.
///
/// Externally tagged (`target: { pvc: {...} }`) per the repo's
/// discriminated-union rule: internally-tagged enums break Kubernetes
/// structural-schema generation. A future expandable source kind cannot compile
/// until every handler accounts for it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SnapshotSourceTarget {
    /// One `PersistentVolumeClaim`, fully qualified.
    Pvc(PvcTargetRef),
}

/// A fully-qualified `PersistentVolumeClaim` reference.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PvcTargetRef {
    /// Namespace of the matched `PersistentVolumeClaim`.
    ///
    /// Explicit rather than inferred from the `Snapshot`'s own namespace: a
    /// `pvcSelector` under a `ClusterRepository` may match across namespaces.
    pub namespace: String,
    /// Name of the matched `PersistentVolumeClaim`.
    pub name: String,
}

/// The shared CSI `VolumeGroupSnapshot` every member of one expansion stages
/// from.
///
/// Pinned to the SPEC, not derived per reconcile, for the same reason
/// `status.staged.stagingTimeoutSeconds` is pinned: the group is an
/// *invocation*-time decision, and a policy edited or deleted mid-run must
/// never move the object a live member is waiting on — or reaping.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotSourceGroup {
    /// Namespace the `VolumeGroupSnapshot` lives in.
    ///
    /// A `VolumeGroupSnapshot` is namespaced and its `source.selector` is
    /// namespace-local, so a selector spanning namespaces yields ONE GROUP PER
    /// NAMESPACE, not one group. The consistency guarantee is per-namespace and
    /// this field is where that shows.
    pub namespace: String,
    /// Name of the shared `VolumeGroupSnapshot`.
    pub volume_group_snapshot_name: String,
}

/// How a `Snapshot` came to exist. Canonical value mirrored from the
/// `kopiur.home-operations.com/origin` label. Origin drives the deletion-policy
/// default: `discovered` backups are forced to `Retain` because the operator did
/// not create those snapshots.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Origin {
    /// Created by a `SnapshotSchedule`; spec carries `policyRef`.
    #[default]
    Scheduled,
    /// Created by `kubectl create` / external automation; spec carries `policyRef`.
    Manual,
    /// Materialized by the catalog scan for a snapshot kopiur didn't produce.
    Discovered,
    /// A `discovered` snapshot whose resolved identity matched a live
    /// `SnapshotPolicy` and was automatically (or explicitly) re-attached to
    /// it: it now carries that policy's config label and is retention-governed
    /// like any produced row, even though the operator did not create the
    /// underlying kopia snapshot.
    Adopted,
    /// A destination-side copy CR minted by a `SnapshotReplication` run: the
    /// kopia snapshot it represents was `snapshot migrate`d from another
    /// repository, not produced by a backup run here. Like `discovered`/
    /// `adopted` it is catalog history — it must never enter the backup-run
    /// machinery — but it is pruned only by its `SnapshotReplication`'s own
    /// pruning mode, never by any policy's GFS retention.
    Replicated,
}

impl Origin {
    /// Every variant, for the label-value ↔ [`parse`](Self::parse) round-trip
    /// tests and consumer-side variant-count guards (e.g. the CLI's
    /// `OriginFilter`). A new variant added without extending this array fails
    /// the round-trip test (and `label_value`/`parse`'s exhaustive matches
    /// won't compile until it is classified).
    pub const ALL: &'static [Self] = &[
        Self::Scheduled,
        Self::Manual,
        Self::Discovered,
        Self::Adopted,
        Self::Replicated,
    ];
}

/// Lifecycle phase of a `Snapshot`.
///
/// ```
/// use kopiur_api::SnapshotPhase;
/// use kopiur_api::common::PhaseLabel;
///
/// // Canonical values round-trip as bare strings.
/// assert_eq!(serde_json::to_value(SnapshotPhase::Succeeded).unwrap(), "Succeeded");
/// let p: SnapshotPhase = serde_json::from_value(serde_json::json!("Running")).unwrap();
/// assert_eq!(p, SnapshotPhase::Running);
///
/// // A phase written by a NEWER operator decodes into `Unknown` (never a
/// // watcher-poisoning serde error) and re-serializes verbatim.
/// let p: SnapshotPhase = serde_json::from_value(serde_json::json!("Quiescing")).unwrap();
/// assert_eq!(p, SnapshotPhase::Unknown("Quiescing".into()));
/// assert_eq!(serde_json::to_value(&p).unwrap(), "Quiescing");
/// assert_eq!(p.label(), "Quiescing");
/// // Never terminal: an unrecognized phase is held and surfaced, not finished.
/// assert!(!p.is_terminal());
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum SnapshotPhase {
    /// Admitted, not yet started (also the default).
    #[default]
    Pending,
    /// Mover Job is in flight.
    Running,
    /// Snapshot created successfully.
    Succeeded,
    /// Mover Job exhausted its retries.
    Failed,
    /// CR is being deleted; finalizer is reclaiming the snapshot.
    Deleting,
    /// Catalog-materialized backup kopiur didn't produce.
    Discovered,
    /// The backup ran to completion but kopia wrote **no new manifest**: the
    /// source was byte-identical to the previous snapshot, and this policy has
    /// [`files.ignoreIdenticalSnapshots`](crate::snapshot_policy::Files::ignore_identical_snapshots)
    /// enabled.
    ///
    /// Terminal, and a **success**: the source was read and hashed, and it is
    /// protected — by the *previous* snapshot, which remains the live restore
    /// point. So an `Unchanged` run advances every liveness signal (last-backup
    /// timestamp, policy health, failure-streak reset) exactly like `Succeeded`.
    ///
    /// What it does NOT do is own a kopia manifest. `status.snapshot` is absent,
    /// the finalizer has nothing to reclaim, and it takes no GFS retention slot
    /// — a restore point that does not exist must not displace one that does.
    /// Recording it as `Succeeded` instead would make the controller resolve
    /// "its" snapshot and find its predecessor's, leaving two CRs claiming one
    /// manifest and the first prune deleting it out from under the second.
    ///
    /// Unreachable unless the policy opts in: the mover pins
    /// `--ignore-identical-snapshots=false` at the identity scope on every run.
    /// See #351.
    Unchanged,
    /// A phase string this build does not recognize — written by a newer
    /// operator during a rolling upgrade, or persisted before this variant set
    /// existed. Decode-compat only: hidden from the CRD schema (the apiserver
    /// rejects it on every new write) and never produced by this build.
    ///
    /// Never terminal, never schedulable, never reapable, never a success —
    /// every consumer holds and surfaces it rather than acting on a phase whose
    /// meaning it does not know.
    Unknown(String),
}

crate::common::phase_serde!(SnapshotPhase, "Lifecycle phase of a `Snapshot`.");

impl Origin {
    /// The stable wire/label value (the serde camelCase encoding), for the
    /// `kopiur.home-operations.com/origin` label and `status.origin` — single
    /// definition so producers (controller, kubectl plugin) cannot drift.
    pub fn label_value(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Manual => "manual",
            Self::Discovered => "discovered",
            Self::Adopted => "adopted",
            Self::Replicated => "replicated",
        }
    }

    /// Strict, TOTAL parse of an origin marker (the `origin` label /
    /// `status.origin` wire value): `None` for anything unrecognized.
    ///
    /// The single inverse of [`label_value`](Self::label_value), so string
    /// matchers (the controller's `resolve_origin`, the webhook's
    /// `backup_origin`) can never silently classify an unknown origin as a
    /// known one. The pre-parse versions of both defaulted unknown strings to
    /// `Manual` — which would have routed a row written by a NEWER operator
    /// (e.g. `replicated` before this variant existed) into the backup-run
    /// machinery and minted a mover Job for a snapshot this build does not
    /// understand. Callers must treat `None` conservatively: warn + inert
    /// handling, never `Manual`.
    pub fn parse(v: &str) -> Option<Self> {
        // One arm per variant (each also pinned by the ALL round-trip test);
        // the trailing arm is the UNKNOWN-string case, not a variant catch-all.
        match v {
            "scheduled" => Some(Self::Scheduled),
            "manual" => Some(Self::Manual),
            "discovered" => Some(Self::Discovered),
            "adopted" => Some(Self::Adopted),
            "replicated" => Some(Self::Replicated),
            _ => None,
        }
    }
}

/// Which operator lifecycle removed a Snapshot (the `pruned-by` annotation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrunedBy {
    /// GFS retention prune (`SnapshotPolicy.spec.retention`).
    Retention,
    /// `SnapshotSchedule.spec.failedJobsHistoryLimit` prune.
    FailedHistory,
    /// Policy-deletion cascade under `onPolicyDelete: Retain` — release the
    /// CR, never contact the repository.
    PolicyCascade,
    /// A `SnapshotReplication`'s own retention prune of its dest-side copy CRs
    /// (`pruning: retention`). An OPERATOR prune exactly like `Retention`:
    /// bounded, deliberate, breaker-exempt. (`pruning: mirrorSource` deletes
    /// deliberately carry NO stamp, so a mass source-vanish classifies EXTERNAL
    /// and the dest repository's breaker holds it.)
    ReplicationRetention,
    /// `SnapshotSchedule.spec.schedule.concurrencyPolicy: Replace` cancelled
    /// this still-unfinished run so the newly-due slot could take its place.
    /// An OPERATOR prune: bounded by construction (at most this schedule's own
    /// unfinished children, at most one slot's worth per fire) and deliberate —
    /// the user asked for cancel-the-old — so it is breaker-EXEMPT. Without the
    /// stamp every `Replace` fire would classify EXTERNAL and a busy schedule
    /// would trip its repository's mass-deletion breaker.
    ReplacedRun,
}

impl PrunedBy {
    /// Every variant, for the annotation-value ↔ [`parse`](Self::parse)
    /// round-trip test. A new variant added without extending this array fails
    /// that test (and the exhaustive matches here and in the controller's
    /// deletion planner won't compile until it is classified).
    pub const ALL: &'static [Self] = &[
        Self::Retention,
        Self::FailedHistory,
        Self::PolicyCascade,
        Self::ReplicationRetention,
        Self::ReplacedRun,
    ];

    /// The stable annotation value stamped by the operator before it deletes a
    /// `Snapshot` as part of its own lifecycle (see [`crate::consts::PRUNED_BY_ANNOTATION`]).
    pub fn annotation_value(self) -> &'static str {
        match self {
            Self::Retention => "retention",
            Self::FailedHistory => "failed-history",
            Self::PolicyCascade => "policy-cascade",
            Self::ReplicationRetention => "replication-retention",
            Self::ReplacedRun => "replaced-run",
        }
    }

    /// Strict parse: `None` for anything unrecognized (the finalizer must treat
    /// that as an EXTERNAL deletion — never guess "operator").
    pub fn parse(v: &str) -> Option<Self> {
        match v {
            "retention" => Some(Self::Retention),
            "failed-history" => Some(Self::FailedHistory),
            "policy-cascade" => Some(Self::PolicyCascade),
            "replication-retention" => Some(Self::ReplicationRetention),
            "replaced-run" => Some(Self::ReplacedRun),
            _ => None,
        }
    }
}

impl SnapshotPhase {
    /// Whether this phase is **terminal**: the operator will do no further work
    /// on the object of its own accord, so a diagnostic must not report it as
    /// in-flight (nor as stuck).
    ///
    /// `Deleting` is deliberately **not** terminal. A CR sitting in `Deleting`
    /// has a finalizer that is still trying to reclaim its kopia snapshot — a
    /// wedged finalizer (an unreachable backend, a held mass-deletion breaker)
    /// is in-flight work that never completes, which is exactly the state worth
    /// surfacing. Classifying it terminal is how a stuck deletion becomes
    /// invisible.
    ///
    /// `Discovered` and `Unchanged` ARE terminal: a discovered CR mirrors a
    /// kopia snapshot the operator did not produce and never advances on its
    /// own, and an `Unchanged` run already finished (successfully, owning no
    /// manifest). A `Discovered` CR that is later deleted moves to `Deleting`
    /// like any other, so nothing is lost by treating the phase itself as done.
    ///
    /// Pure + exhaustive so the single definition lives in one tested place —
    /// the CLI and the controller must never disagree about what "still
    /// working" means.
    ///
    /// ```
    /// use kopiur_api::SnapshotPhase;
    ///
    /// assert!(SnapshotPhase::Succeeded.is_terminal());
    /// assert!(SnapshotPhase::Failed.is_terminal());
    /// assert!(SnapshotPhase::Discovered.is_terminal());
    /// assert!(SnapshotPhase::Unchanged.is_terminal());
    /// assert!(!SnapshotPhase::Pending.is_terminal());
    /// assert!(!SnapshotPhase::Running.is_terminal());
    /// // A wedged finalizer is in-flight work, not a finished object.
    /// assert!(!SnapshotPhase::Deleting.is_terminal());
    /// // An unrecognized phase is never terminal — hold and surface it.
    /// assert!(!SnapshotPhase::Unknown("Quiescing".into()).is_terminal());
    /// ```
    pub fn is_terminal(&self) -> bool {
        match self {
            Self::Succeeded | Self::Failed | Self::Discovered | Self::Unchanged => true,
            Self::Pending | Self::Running | Self::Deleting => false,
            // Conservative surface-it policy: a phase this build cannot
            // interpret must never be reported as finished work, or a newer
            // operator's in-flight (or wedged) object goes invisible to an
            // older CLI/reconciler. Not-terminal keeps it in every "still
            // working / worth looking at" set.
            Self::Unknown(_) => false,
        }
    }

    /// Whether this phase is the **decode sentinel** — a value the running build
    /// cannot interpret, kept verbatim by [`Unknown`](Self::Unknown) instead of
    /// failing the whole typed `list()`/watch (#359, defect 3).
    ///
    /// The contract is narrow on purpose, and it is the reason this is a method
    /// rather than an inline `matches!` at each caller: `true` means *only*
    /// "this string is not a phase this binary knows", never "unusual" or
    /// "not one I handle". A canonical variant added to this enum later is by
    /// definition **not** the sentinel, so `false` is the right answer for it —
    /// which is exactly why the exhaustive `match` below is written out. Callers
    /// asking a set-shaped question ("is this finished?", "is this a failure?")
    /// want [`is_terminal`](Self::is_terminal) or their own exhaustive match,
    /// not this.
    ///
    /// ```
    /// use kopiur_api::SnapshotPhase;
    ///
    /// assert!(SnapshotPhase::Unknown("Quiescing".into()).is_unknown());
    /// assert!(!SnapshotPhase::Succeeded.is_unknown());
    /// assert!(!SnapshotPhase::Failed.is_unknown());
    /// assert!(!SnapshotPhase::Deleting.is_unknown());
    /// ```
    pub fn is_unknown(&self) -> bool {
        match self {
            Self::Unknown(_) => true,
            Self::Pending
            | Self::Running
            | Self::Succeeded
            | Self::Failed
            | Self::Deleting
            | Self::Discovered
            | Self::Unchanged => false,
        }
    }
}

impl crate::common::PhaseLabel for SnapshotPhase {
    const ALL: &'static [Self] = &[
        Self::Pending,
        Self::Running,
        Self::Succeeded,
        Self::Failed,
        Self::Deleting,
        Self::Discovered,
        Self::Unchanged,
    ];
    fn label(&self) -> &str {
        match self {
            Self::Pending => "Pending",
            Self::Running => "Running",
            Self::Succeeded => "Succeeded",
            Self::Failed => "Failed",
            Self::Deleting => "Deleting",
            Self::Discovered => "Discovered",
            Self::Unchanged => "Unchanged",
            Self::Unknown(s) => s,
        }
    }
    fn unknown(raw: String) -> Self {
        Self::Unknown(raw)
    }
}

/// Observed state of a [`Snapshot`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotStatus {
    /// Current lifecycle phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<SnapshotPhase>,
    /// Canonical origin (also mirrored to the `origin` label).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// `metadata.generation` last reconciled, for staleness detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// The kopia artifact this CR represents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<SnapshotInfo>,
    /// Start/end/duration of the snapshot run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<SnapshotTiming>,
    /// Byte/file counts parsed from kopia's JSON output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<SnapshotStats>,
    /// The mover Job backing this run; absent for discovered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<JobStatus>,
    /// Frozen recipe values at run time (scheduled/manual).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<ResolvedSnapshot>,
    /// Standard Kubernetes conditions (e.g. `SourcesQuiesced`, `SnapshotCreated`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
    /// The last lines of the run's output, written by the mover at the terminal transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_tail: Option<String>,
    /// Structured terminal-failure detail (kopia error class, stderr tail, retry hint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<crate::common::FailureBlock>,
    /// The observed kopia-side pin state: `Some(true)` if pinned, `Some(false)` if unpinned, `None` before any pin reconcile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    /// Hook-execution bookkeeping so each hook list runs exactly once per Snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<HookExecutionStatus>,
    /// The CSI staging objects the run created for `copyMethod: Snapshot`/`Clone`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged: Option<StagedSources>,
    /// RFC 3339 timestamp of the first reconcile where the repository was `Ready`
    /// but a `spec.preflight` check was failing. The one-shot anchor for the
    /// preflight `timeout` deadline (so the budget covers preflight only, not the
    /// earlier repository-not-Ready wait). Cleared once every preflight check passes,
    /// so a later failing episode gets a fresh budget rather than a stale anchor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preflight_since: Option<String>,
    /// Post-run cleanup bookkeeping, so each cleanup runs at most once per Snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<CleanupStatus>,
    /// The mover identity recorded on the kopia snapshot itself (the
    /// `kopiur-meta` tag): the resolved effective uid/gid/fsGroup the backup ran
    /// as, plus its provenance. Produced runs stamp this at launch (from the
    /// same value written into the tag); discovered rows decode it from the tag
    /// during the catalog scan. Absent for pre-feature snapshots, foreign
    /// backups without the tag, or a tag this operator version cannot decode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded: Option<crate::recorded::RecordedSnapshotMeta>,
    /// Lineage for `origin: replicated` rows: the source repository, source
    /// manifest id, and `startTime` the copy was migrated from. Written by the
    /// `SnapshotReplication` mover in the same atomic PATCH as
    /// `status.snapshot`; absent on every other origin. See [`CopiedFrom`] for
    /// why this lives on the CR rather than as kopia tags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_from: Option<CopiedFrom>,
}

/// Markers for the cleanups a finished run performs. Used by `Snapshot` (one-shot,
/// described below) and by `Restore`, where the marker is cleared each time a new
/// mover Job launches, because a populator restore runs once per claiming PVC.
///
/// One-shot markers for the cleanups a terminal `Snapshot` performs, mirroring
/// [`HookExecutionStatus`]: the stamp IS the idempotence, so a stamped Snapshot's
/// steady-state reconcile is a no-op forever.
///
/// This is not just tidiness. A terminal `Snapshot` is re-reconciled every 10
/// minutes for the whole retention window (the steady-state requeue), and it is
/// retained as long as the kopia snapshot it owns — months. An ungated cleanup
/// probe would therefore re-issue its GETs against the apiserver, per Snapshot,
/// forever, to re-discover that there is nothing left to clean. `pin_job_may_exist`
/// exists in the same reconciler for exactly this reason.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CleanupStatus {
    /// When the run's projected credential Secrets were reclaimed (RFC 3339);
    /// absent until the reap has run. A projected copy is only needed while a mover
    /// Job can still load it via `envFrom`, but it is owner-ref'd to this CR, which
    /// long outlives that Job — so without an explicit reap it would sit in the
    /// workload namespace holding live repository credentials until the CR is pruned
    /// (#240).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creds_reaped_at: Option<String>,
}

/// The CSI staging objects a backup created so kopia reads a point-in-time copy of the source PVC.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StagedSources {
    /// Name of the shared CSI `VolumeGroupSnapshot` this member staged from,
    /// when the recipe asked for a consistency group
    /// ([`groupBy: VolumeGroupSnapshot`](crate::snapshot_policy::GroupBy)).
    ///
    /// Recorded because the group is otherwise invisible: it deliberately
    /// carries no ownerReferences (see `io::group_staging`), so this is how an
    /// operator tells which capture a backup came from — and how `kubectl
    /// kopiur doctor` finds one that outlived its members.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_group_snapshot_name: Option<String>,
    /// The resolved capture method (`Snapshot` or `Clone`) that produced this stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_method: Option<String>,
    /// Name of the `VolumeSnapshot` created from the source PVC (`copyMethod: Snapshot` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_snapshot_name: Option<String>,
    /// Name of the staged `PersistentVolumeClaim` the mover mounts in place of the live source PVC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc_name: Option<String>,
    /// `true` once the stage is ready for the mover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<bool>,
    /// StorageClass of the staged PVC — `spec.staging.storageClassName` when set,
    /// else the source PVC's class, else (a statically-provisioned source) the class
    /// Kopiur picked for the source's CSI driver. Pinned for observability (e.g. confirming a
    /// CephFS shallow-clone class actually took effect).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class_name: Option<String>,
    /// The resolved `spec.staging.timeout` (seconds) pinned when the stage was
    /// stamped, so the running-Job staged-PVC bind watchdog never re-resolves a
    /// policy that may have been edited or deleted mid-run. `0` = wait
    /// indefinitely.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staging_timeout_seconds: Option<i64>,
}

/// When each hook list completed.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookExecutionStatus {
    /// When the `beforeSnapshot` list completed (RFC3339); absent until it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_completed_at: Option<String>,
    /// When the `afterSnapshot` list completed (RFC3339); absent until it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_completed_at: Option<String>,
}

/// Identifies the kopia snapshot a [`Snapshot`] CR owns.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotInfo {
    /// kopia's snapshot ID — the handle the finalizer uses to delete content.
    #[serde(rename = "kopiaSnapshotID")]
    pub kopia_snapshot_id: String,
    /// The `username@hostname:path` identity recorded for this snapshot.
    pub identity: ResolvedIdentity,
    /// The kopia snapshot description (`snapshot create --description`), when
    /// one is recorded and non-empty. For discovered rows this is copied from
    /// the repository listing TRUNCATED to 1024 bytes (char-boundary-safe) —
    /// the value is foreign-writer-controlled and must never fail the CR write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Timing of a snapshot run.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotTiming {
    /// RFC3339 start time of the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<String>,
    /// RFC3339 end time of the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_time: Option<String>,
    /// Wall-clock duration in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<i64>,
}

/// Stats populated from kopia's JSON output.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotStats {
    /// Total logical size of the snapshot in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<i64>,
    /// Bytes newly uploaded this run (after dedup/compression).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_new: Option<i64>,
    /// Count of files new since the previous snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_new: Option<i64>,
    /// Count of files changed since the previous snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_modified: Option<i64>,
    /// Count of files unchanged since the previous snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_unchanged: Option<i64>,
    /// Count of source entries kopia could not read and excluded, making the snapshot incomplete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_failed: Option<i64>,
}

/// The mover Job backing a scheduled/manual `Snapshot`; absent for discovered.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct JobStatus {
    /// Name of the mover `Job`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Namespace of the mover `Job` and its staged PVC when they are not in the
    /// `Snapshot`'s own namespace: set under the repository's
    /// `execution.mode: Central`, absent otherwise. Pinned before anything is
    /// created there, so cleanup finds the objects even after the repository's
    /// `execution` is edited or the repository is deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Number of attempts so far (bounded by `failurePolicy.backoffLimit`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts: Option<i32>,
}

/// Frozen recipe values pinned at run time.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSnapshot {
    /// The repository this run targeted, frozen at run time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<RepositoryRef>,
    /// The concrete PVCs + source paths backed up this run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<ResolvedSource>,
    /// The recipe's `spec.credentialProjection` as it stood for this run.
    ///
    /// The deletion path re-projects the mover's credentials, but the opt-in lives on the
    /// `SnapshotPolicy` — which a user may delete first. Pinning it here lets the finalizer
    /// honor the opt-in that was actually in force, instead of reading an absent recipe as
    /// "projection off" and blocking on a Secret that was never meant to be namespace-local
    /// (#255). Absent only on a `Snapshot` that predates the pin or never ran; a run always
    /// writes it, including `enabled: false`, so absent stays distinguishable from off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_projection: Option<CredentialProjection>,
    /// The kopia cache budgets this run's mover was given, resolved from
    /// `mover.cache` (percent/size/MiB and the capacity defaults) against the cache
    /// volume it mounted (#613). Absent on a `Snapshot` that predates the pin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<crate::common::ResolvedCache>,
}

/// Lineage of an `origin: replicated` row: where the copy came from.
///
/// `kopia snapshot migrate` cannot stamp tags onto the migrated manifest (it
/// preserves the source manifest verbatim apart from assigning a new manifest
/// id), so the provenance a dest-side copy CR needs — which repository it was
/// copied FROM, which source manifest it corresponds to, and the `startTime`
/// migrate keys idempotency on — cannot live in the kopia repository. It lives
/// here, written by the replication mover in the same atomic status PATCH that
/// records the destination manifest (`status.snapshot.kopiaSnapshotID`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CopiedFrom {
    /// The SOURCE repository the snapshot was migrated from (the
    /// `SnapshotReplication`'s `sourceRef`, resolved at run time).
    pub repository: RepositoryRef,
    /// The kopia manifest id the snapshot had in the SOURCE repository.
    /// Migrate assigns a NEW manifest id on the destination
    /// (`status.snapshot.kopiaSnapshotID`); this is the old one, kept for
    /// cross-repository correlation.
    pub source_manifest_id: String,
    /// The snapshot's RFC3339 `startTime` — preserved verbatim by migrate and
    /// the key (together with the identity triple) both idempotent re-migration
    /// and `pruning: mirrorSource` correlate source and destination rows on.
    pub start_time: String,
}

/// One resolved source backed up by a run — a concrete PVC and its kopia path.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSource {
    /// `namespace/name` of the PVC, as kopia sees it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc: Option<String>,
    /// The source path kopia recorded for this PVC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
}

/// Derive the repository a `Snapshot` belongs to, in fixed precedence order:
///
/// 1. `status.resolved.repository` — the run-time pin every *produced*
///    snapshot records (controller-written, authoritative);
/// 2. `spec.repository` — the mint-time pin a multi-repo policy fan-out child
///    or a `SnapshotReplication` copy CR carries (present before any status
///    has been written, and the only pin such a CR is guaranteed to have);
/// 3. the `Repository`/`ClusterRepository` controller `ownerReference` a
///    *discovered* snapshot carries (it has neither block).
///
/// Pure. Shared by the `Restore` reconciler (`spec.repository` derivation for
/// `snapshotRef`) and the `kubectl kopiur` browse data-plane, so the
/// derivation rule cannot fork.
pub fn repository_ref_for(snap: &Snapshot) -> Option<RepositoryRef> {
    use crate::common::RepositoryKind;
    if let Some(rref) = snap
        .status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .and_then(|r| r.repository.clone())
    {
        return Some(rref);
    }
    if let Some(rref) = snap.spec.repository.clone() {
        return Some(rref);
    }
    let owners = snap
        .metadata
        .owner_references
        .as_deref()
        .unwrap_or_default();
    owners.iter().find_map(|o| {
        if o.api_version != crate::consts::API_VERSION {
            return None;
        }
        let kind = match o.kind.as_str() {
            "Repository" => RepositoryKind::Repository,
            "ClusterRepository" => RepositoryKind::ClusterRepository,
            _ => return None,
        };
        Some(RepositoryRef {
            kind,
            name: o.name.clone(),
            // Absent = resolved relative to the Snapshot's own namespace.
            namespace: None,
        })
    })
}

/// The mover configuration a backup run actually uses: `Snapshot.spec.mover`
/// merged over the recipe's `SnapshotPolicy.spec.mover` (#464).
///
/// **Pure**, so the controller, the admission webhook and the CLI all read one
/// answer — the layer order can never fork between them. The repository's
/// `moverDefaults` is NOT folded in here: it enters underneath this result in
/// [`resolve_mover`](crate::common::resolve_mover), which every consumer already
/// calls, giving the full ladder
/// `hardened ⊂ moverDefaults ⊂ inherited ⊂ policy.mover ⊂ snapshot.mover`.
/// [`MoverSpec::merge_over`]'s context merge is associative, so pre-folding the
/// top two layers here is identical to a flat merge of all five.
///
/// `None` only when neither layer sets a mover at all, so a Snapshot that carries
/// none resolves byte-identically to the pre-feature behavior.
pub fn effective_backup_mover(
    snapshot: &SnapshotSpec,
    policy: &crate::snapshot_policy::SnapshotPolicySpec,
) -> Option<MoverSpec> {
    match (snapshot.mover.as_ref(), policy.mover.as_ref()) {
        (None, base) => base.cloned(),
        (Some(over), base) => Some(over.merge_over(base)),
    }
}

/// THE repository a policy-child `Snapshot` runs against, resolved from the
/// mint-time pin + the referenced policy's repository set. **Pure.** This is
/// the single decision every launch/deletion/pin/preflight path shares, so
/// multi-repo pin semantics cannot fork between consumers.
///
/// The rule, in order:
///
/// 1. **No `policyRef`** — this is NOT a policy child (a `SnapshotReplication`
///    copy CR, or a discovered row): the `policy` argument is not this row's
///    recipe and is ignored; the row's own derivation
///    ([`repository_ref_for`]: status pin → spec pin → owner ref) answers, or
///    [`ValidationError::SnapshotRepositoryUnresolvable`] when it has none.
/// 2. **Pin present** (`spec.repository`) — the pin wins, but it must still be
///    a member of the policy's CURRENT repository set (compared by normalized
///    [`repo_key`](crate::common::repo_key) against `policy_ns`); a pin the
///    recipe no longer lists is the terminal
///    [`ValidationError::SnapshotPinNotInPolicy`] ("the recipe was edited out
///    from under this Snapshot's pin"), never a silent re-target.
/// 3. **No pin, single-repo policy** — the policy's one `spec.repository`,
///    verbatim (byte-identical to the pre-multi-repo behavior).
/// 4. **No pin, multi-repo policy** —
///    [`ValidationError::MultiRepoSnapshotUnpinned`]: the controller-side
///    backstop of the admission rule; repository #1 is never guessed.
///
/// A malformed policy (neither/both repository shapes) surfaces as its
/// [`ValidationError::PolicyRepositoryExactlyOne`].
pub fn effective_repository_ref(
    snap: &Snapshot,
    policy: &crate::snapshot_policy::SnapshotPolicySpec,
    policy_ns: &str,
) -> Result<RepositoryRef, crate::error::ValidationError> {
    use crate::common::repo_key;
    use crate::snapshot_policy::{PolicyRepositories, policy_repositories};
    use kube::ResourceExt;

    if snap.spec.policy_ref.is_none() {
        return repository_ref_for(snap).ok_or_else(|| {
            crate::error::ValidationError::SnapshotRepositoryUnresolvable {
                snapshot: snap.name_any(),
            }
        });
    }
    let repos = policy_repositories(policy)?;
    if let Some(pin) = snap.spec.repository.as_ref() {
        // The pin was stamped NORMALIZED at mint, so keying it against the
        // policy's namespace is stable; the members normalize against the same
        // namespace the policy resolves them in.
        let pin_key = repo_key(pin, policy_ns);
        let members: Vec<&RepositoryRef> = match repos {
            PolicyRepositories::Single(r) => vec![r],
            PolicyRepositories::Multi(rs) => rs.iter().collect(),
        };
        return match members.iter().find(|m| repo_key(m, policy_ns) == pin_key) {
            Some(_) => Ok(pin.clone()),
            None => Err(crate::error::ValidationError::SnapshotPinNotInPolicy {
                pin: pin_key,
                policy: snap
                    .spec
                    .policy_ref
                    .as_ref()
                    .map(|p| p.name.clone())
                    .unwrap_or_default(),
                valid: members
                    .iter()
                    .map(|m| repo_key(m, policy_ns))
                    .collect::<Vec<_>>()
                    .join(", "),
            }),
        };
    }
    match repos {
        PolicyRepositories::Single(r) => Ok(r.clone()),
        PolicyRepositories::Multi(_) => {
            Err(crate::error::ValidationError::MultiRepoSnapshotUnpinned {
                policy: snap
                    .spec
                    .policy_ref
                    .as_ref()
                    .map(|p| p.name.clone())
                    .unwrap_or_default(),
            })
        }
    }
}

#[cfg(test)]
mod tests;
