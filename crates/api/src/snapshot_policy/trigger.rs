//! `SnapshotPolicy.spec.trigger` — the GitOps manual trigger — and its status
//! (`status.trigger`).
//!
//! A trigger is a free-form token in the spec. Each new token value runs the
//! policy once: one `Snapshot` per current (repository x source) cell. Because
//! the token lives in the spec, a GitOps tool can request a backup simply by
//! committing a new value (an image tag, a release version, a date) and can
//! wait on the result through the policy's conditions.

use crate::common::PhaseLabel;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What a trigger does when the policy currently matches no sources.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum OnNoSources {
    /// Keep the token unspent: its phase stays `Pending` (reason
    /// `NoSourcesMatched`) and it runs as soon as a source appears. It does not
    /// hold `Ready`, so a policy whose `pvcSelector` legitimately matches
    /// nothing yet does not block a GitOps rollout. The default.
    #[default]
    Defer,
    /// Same as `Defer`, but under `readiness.mode: RunOutcome` the pending
    /// token also holds `Ready` (`Reconciling`) until it has run. Choose this
    /// when a rollout must not proceed without the backup actually happening.
    Hold,
}

/// What a trigger does when a run of the same cell is already in flight.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum TriggerConcurrency {
    /// Do not start a cell's trigger run while another run of that cell (a
    /// scheduled run, a manual run, or an earlier token's run) is still in
    /// flight; start it once that run finishes. Earlier runs are never
    /// cancelled. The default: it avoids two movers reading one volume.
    #[default]
    Wait,
    /// Start the trigger run immediately, alongside any run already in flight.
    /// Choose this when the trigger must not be delayed by a long-running
    /// scheduled backup.
    Allow,
}

/// The GitOps manual trigger (`spec.trigger`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TriggerSpec {
    /// Free-form token; every NEW value runs the policy once (one `Snapshot`
    /// per current (repository x source) cell). Re-applying the value the
    /// policy ran last is a no-op, and so is removing the field; a value
    /// different from the last one always runs, even one used earlier. A failed
    /// trigger is final for its token: change the value to retry. Any non-empty
    /// string up to 253 bytes works — an image tag, a release version or a
    /// timestamp are typical. Absent by default (no trigger).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual: Option<String>,
    /// What to do when the policy currently matches no sources. Default
    /// `Defer` (the token waits for a source without holding `Ready`); set
    /// `Hold` to also hold `Ready` under `readiness.mode: RunOutcome` until the
    /// token has run.
    #[serde(default)]
    #[schemars(default = "default_on_no_sources")]
    pub on_no_sources: OnNoSources,
    /// What to do when a cell already has a run in flight. Default `Wait`
    /// (start the trigger run once it finishes); set `Allow` to start it
    /// immediately.
    #[serde(default)]
    #[schemars(default = "default_trigger_concurrency")]
    pub concurrency: TriggerConcurrency,
}

/// schemars default for [`TriggerSpec::on_no_sources`] — `Defer`.
fn default_on_no_sources() -> OnNoSources {
    OnNoSources::Defer
}

/// schemars default for [`TriggerSpec::concurrency`] — `Wait`.
fn default_trigger_concurrency() -> TriggerConcurrency {
    TriggerConcurrency::Wait
}

/// Lifecycle of the run a trigger token requested (`status.trigger.phase`).
///
/// **Closed on the wire, open on decode** — the `phase_serde!` contract: the
/// CRD schema admits exactly `Pending`/`Running`/`Succeeded`/`Failed`, and
/// [`Self::Unknown`] exists only so a value written by a newer kopiur decodes
/// instead of failing the typed watch for the whole Kind.
///
/// ```
/// use kopiur_api::snapshot_policy::TriggerPhase;
///
/// assert!(TriggerPhase::Failed.is_terminal());
/// let p: TriggerPhase = serde_json::from_value(serde_json::json!("Queued")).unwrap();
/// assert_eq!(p, TriggerPhase::Unknown("Queued".into()));
/// assert!(!p.is_terminal());
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TriggerPhase {
    /// The token is recorded but its `Snapshot`s are not created yet (the
    /// policy is suspended, its repositories are not ready, it matches no
    /// sources, or a cell is waiting for an in-flight run).
    Pending,
    /// The token's `Snapshot`s exist and at least one is still running.
    Running,
    /// Every `Snapshot` the token created succeeded.
    Succeeded,
    /// Every `Snapshot` the token created finished and at least one failed.
    /// Final for this token: change `spec.trigger.manual` to retry.
    Failed,
    /// A phase string this build does not recognize (newer operator).
    /// Decode-compat only — hidden from the CRD schema, never produced by this
    /// build. Never terminal.
    Unknown(String),
}

crate::common::phase_serde!(
    TriggerPhase,
    "Lifecycle of the run a trigger token requested. Closed enum."
);

impl PhaseLabel for TriggerPhase {
    const ALL: &'static [Self] = &[Self::Pending, Self::Running, Self::Succeeded, Self::Failed];
    fn label(&self) -> &str {
        match self {
            Self::Pending => "Pending",
            Self::Running => "Running",
            Self::Succeeded => "Succeeded",
            Self::Failed => "Failed",
            Self::Unknown(s) => s,
        }
    }
    fn unknown(raw: String) -> Self {
        Self::Unknown(raw)
    }
}

impl TriggerPhase {
    /// Whether the token's run is finished, so its phase is pinned for that
    /// token (later retention pruning of its `Snapshot`s never changes it).
    /// Exhaustive on purpose: a phase added later must state whether it ends
    /// the run. `Unknown` is never terminal.
    pub fn is_terminal(&self) -> bool {
        match self {
            Self::Succeeded | Self::Failed => true,
            Self::Pending | Self::Running | Self::Unknown(_) => false,
        }
    }
}

/// The most recent trigger token's run (`status.trigger`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TriggerStatus {
    /// The `spec.trigger.manual` token this status reflects, verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual: Option<String>,
    /// The hash that identifies this run: the value of the
    /// `kopiur.home-operations.com/trigger-token` annotation on its
    /// `Snapshot`s, whose first 8 characters are in their names. Every request
    /// gets its own, so setting a token value that was used before (`v1`, then
    /// `v2`, then `v1` again) starts a new run with new `Snapshot`s instead of
    /// reusing the earlier run's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Where the token's run is in its lifecycle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<TriggerPhase>,
    /// Machine-readable reason for the current phase (e.g. `NoSourcesMatched`,
    /// `WaitingForInFlightRun`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The frozen manifest of `Snapshot`s this token runs, one per (repository
    /// x source) cell, fixed when the token's run starts — so a source added
    /// later is not part of it. Some may not exist yet (under `concurrency:
    /// Wait` a cell waits for an in-flight run of that cell first);
    /// `children` records which have been seen and how each turned out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snapshots: Vec<String>,
    /// The phase of each of the token's `Snapshot`s (keyed by name), as last
    /// observed by the controller: `Running`, `Succeeded` (also for a run that
    /// found nothing changed) or `Failed`. A finished entry never changes. A
    /// `Snapshot` that was deleted before it finished is recorded `Failed`, and
    /// a `Snapshot` that is listed in `snapshots` but has no entry here has not
    /// been seen yet.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub children: std::collections::BTreeMap<String, TriggerPhase>,
    /// RFC3339 instant the controller first saw this token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_at: Option<String>,
    /// RFC3339 instant the token's run reached a terminal phase.
    // Deliberately serialized EVEN WHEN `None` (no `skip_serializing_if`), for
    // the same reason as `common::ReplicationManualRunStatus::completed_at`: a
    // non-terminal phase emits `"completedAt": null` so the merge-patch CLEARS
    // the previous token's stamp instead of leaving it standing over a fresh
    // `Pending`/`Running` (#394). The apiserver answers that null by deleting
    // the key (plain RFC-7386) or by storing the null verbatim — a nullable CRD
    // field on k8s 1.33 was observed doing the latter — and both decode back to
    // `None`, so no stale timestamp survives either way.
    //
    // This depends on `patch_status` sending `kube::api::Patch::Merge`
    // (`crates/controller/src/io/apply.rs`). Under `Patch::Apply` an explicit
    // null does NOT clear the field, and this contract silently breaks.
    //
    // Kept a plain comment rather than rustdoc on purpose: doc comments become
    // the CRD `description` (`kubectl explain`, docs/src/content/docs/field-reference.md),
    // and serde mechanics are not the user's business.
    #[serde(default)]
    pub completed_at: Option<String>,
}
