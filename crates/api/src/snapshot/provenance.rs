//! How a `Snapshot` came to exist (`Origin`) and which operator lifecycle
//! removed it (`PrunedBy`) — the label/annotation markers and their parsers.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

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
    /// A `SnapshotReplication` found that this copy's kopia snapshot no longer
    /// exists in the destination (something other than Kopiur deleted it), so
    /// the CR describes nothing. Release the CR and never contact the
    /// repository: the snapshot may since have been copied again under a new id,
    /// and the finalizer's stale-id self-heal would delete that new copy (#935).
    MissingCopy,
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
        Self::MissingCopy,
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
            Self::MissingCopy => "replication-missing-copy",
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
            "replication-missing-copy" => Some(Self::MissingCopy),
            _ => None,
        }
    }
}
