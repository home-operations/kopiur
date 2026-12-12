//! Run-outcome readiness: whether a parent's kstatus `Ready` also reflects how
//! the runs it produces turned out ([`ReadinessSpec`] / [`PolicyReadinessSpec`]),
//! and the closed verdict a completed run resolves to ([`RunVerdict`]).
//!
//! Shared by `SnapshotSchedule`, `SnapshotPolicy` and `Maintenance`. The
//! controller always records the latest outcome (the `LastRunSucceeded`
//! condition); these knobs only decide whether that outcome is folded into
//! `Ready`.

use crate::common::PhaseLabel;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What a parent's `Ready` condition answers.
///
/// ```
/// use kopiur_api::common::ReadinessMode;
///
/// assert_eq!(ReadinessMode::default(), ReadinessMode::Reconciled);
/// assert_eq!(serde_json::to_value(ReadinessMode::RunOutcome).unwrap(), "RunOutcome");
/// ```
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum ReadinessMode {
    /// `Ready` means "the configuration is valid and being reconciled", exactly
    /// as before this knob existed. A failed run is still reported (on the
    /// `LastRunSucceeded` condition) but does not make the object un-Ready.
    /// The default.
    #[default]
    Reconciled,
    /// `Ready` also requires the runs to be succeeding: once `failureThreshold`
    /// consecutive runs have failed, `Ready` goes `False` (`Stalled`, reason
    /// `LastRunFailed`) until a later run succeeds. Choose this when a GitOps
    /// health check (Flux `healthChecks`, Argo CD health, `kubectl wait
    /// --for=condition=Ready`) should gate on backups actually working.
    RunOutcome,
}

/// Which runs count toward a `SnapshotPolicy`'s run verdict.
///
/// ```
/// use kopiur_api::common::CountedRuns;
///
/// assert_eq!(CountedRuns::default(), CountedRuns::All);
/// ```
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum CountedRuns {
    /// Every run the policy produced counts: scheduled runs, `spec.trigger`
    /// runs, and ad-hoc manual runs (`kubectl kopiur snapshot now`, the web
    /// console, a hand-applied `Snapshot`). The default.
    #[default]
    All,
    /// Only scheduled runs and `spec.trigger` runs count; an ad-hoc manual run
    /// neither fails nor heals the verdict. Choose this when people run
    /// experimental one-off backups that should not move the policy's health.
    ScheduledAndTriggered,
}

/// Readiness knobs for `SnapshotSchedule` and `Maintenance` (`spec.readiness`).
///
/// Absent means [`ReadinessSpec::default`]; read it through
/// [`effective_readiness`].
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessSpec {
    /// Whether run outcomes are folded into `Ready`. Default `Reconciled`
    /// (they are not; the `LastRunSucceeded` condition still reports them).
    /// Set `RunOutcome` to make GitOps health checks gate on runs succeeding.
    #[serde(default)]
    #[schemars(default = "default_readiness_mode")]
    pub mode: ReadinessMode,
    /// How many consecutive failed runs it takes before `Ready` goes `False`
    /// under `mode: RunOutcome` (a schedule counts slots; `Maintenance` counts
    /// quick and full runs separately). Default `1`: the first failure gates.
    /// Raise it to tolerate a flaky run or two before alerting. Ignored under
    /// `mode: Reconciled`; `LastRunSucceeded` always reports the latest run
    /// regardless of this value. Must be at least `1`.
    #[serde(default = "default_failure_threshold")]
    #[schemars(default = "default_failure_threshold", range(min = 1))]
    pub failure_threshold: u32,
}

impl Default for ReadinessSpec {
    /// `Reconciled`, threshold `1` — what an absent `spec.readiness` (and an
    /// empty `readiness: {}`) means.
    fn default() -> Self {
        Self {
            mode: ReadinessMode::default(),
            failure_threshold: default_failure_threshold(),
        }
    }
}

/// Readiness knobs for `SnapshotPolicy` (`spec.readiness`): [`ReadinessSpec`]
/// plus `countedRuns`, which only a policy has (a schedule's and a
/// maintenance's runs are all scheduled or annotation-requested). A separate
/// type so the inapplicable knob is unrepresentable on the other kinds.
///
/// Absent means [`PolicyReadinessSpec::default`]; read it through
/// [`effective_policy_readiness`].
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PolicyReadinessSpec {
    /// Whether run outcomes are folded into `Ready`. Default `Reconciled`
    /// (they are not; the `LastRunSucceeded` condition still reports them).
    /// Set `RunOutcome` to make GitOps health checks gate on this policy's
    /// backups succeeding, including runs started by `spec.trigger.manual`.
    #[serde(default)]
    #[schemars(default = "default_readiness_mode")]
    pub mode: ReadinessMode,
    /// How many consecutive failed runs of any one (repository x source) cell
    /// it takes before `Ready` goes `False` under `mode: RunOutcome`. Default
    /// `1`: the first failure gates. Raise it to tolerate a flaky run or two
    /// before alerting. Ignored under `mode: Reconciled`; `LastRunSucceeded`
    /// always reports the latest runs regardless of this value. Must be at
    /// least `1`.
    #[serde(default = "default_failure_threshold")]
    #[schemars(default = "default_failure_threshold", range(min = 1))]
    pub failure_threshold: u32,
    /// Which runs count toward the policy's verdict. Default `All`. Set
    /// `ScheduledAndTriggered` to keep ad-hoc manual runs (`kubectl kopiur
    /// snapshot now`, the web console, a hand-applied `Snapshot`) from failing
    /// or healing the policy's health.
    #[serde(default)]
    #[schemars(default = "default_counted_runs")]
    pub counted_runs: CountedRuns,
}

impl Default for PolicyReadinessSpec {
    /// `Reconciled`, threshold `1`, `All` — what an absent `spec.readiness`
    /// (and an empty `readiness: {}`) means.
    fn default() -> Self {
        Self {
            mode: ReadinessMode::default(),
            failure_threshold: default_failure_threshold(),
            counted_runs: CountedRuns::default(),
        }
    }
}

/// serde/schemars default for `failureThreshold` — `1`. A named fn so it backs
/// both attributes, which is what makes schemars 1 emit the schema `default:`.
fn default_failure_threshold() -> u32 {
    1
}

/// schemars default for `mode` — `Reconciled`.
fn default_readiness_mode() -> ReadinessMode {
    ReadinessMode::Reconciled
}

/// schemars default for `countedRuns` — `All`.
fn default_counted_runs() -> CountedRuns {
    CountedRuns::All
}

/// The effective schedule/maintenance readiness: `spec.readiness` when present,
/// else the defaults. (A default nested under an ABSENT optional sub-object does
/// not materialize server-side, so every read goes through this resolver.)
///
/// ```
/// use kopiur_api::common::{effective_readiness, ReadinessMode};
///
/// let r = effective_readiness(None);
/// assert_eq!((r.mode, r.failure_threshold), (ReadinessMode::Reconciled, 1));
/// ```
pub fn effective_readiness(s: Option<&ReadinessSpec>) -> ReadinessSpec {
    s.copied().unwrap_or_default()
}

/// The effective policy readiness: `spec.readiness` when present, else the
/// defaults. Same contract as [`effective_readiness`].
///
/// ```
/// use kopiur_api::common::{effective_policy_readiness, CountedRuns};
///
/// assert_eq!(effective_policy_readiness(None).counted_runs, CountedRuns::All);
/// ```
pub fn effective_policy_readiness(s: Option<&PolicyReadinessSpec>) -> PolicyReadinessSpec {
    s.copied().unwrap_or_default()
}

/// How a completed run turned out.
///
/// A run whose kopia snapshot found nothing to upload (`Snapshot` phase
/// `Unchanged`) is a success: it folds to [`Self::Succeeded`].
///
/// **Closed on the wire, open on decode** — the `phase_serde!` contract: the
/// CRD schema admits exactly `Succeeded`/`Failed`, and [`Self::Unknown`] exists
/// only so a value written by a newer kopiur decodes instead of failing the
/// typed watch for the whole Kind.
///
/// ```
/// use kopiur_api::common::RunVerdict;
///
/// assert_eq!(serde_json::to_value(RunVerdict::Failed).unwrap(), "Failed");
/// let v: RunVerdict = serde_json::from_value(serde_json::json!("Partial")).unwrap();
/// assert_eq!(v, RunVerdict::Unknown("Partial".into()));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunVerdict {
    /// The run completed successfully (including a no-change `Unchanged` run).
    Succeeded,
    /// The run failed.
    Failed,
    /// A verdict string this build does not recognize (newer operator).
    /// Decode-compat only — hidden from the CRD schema, never produced by this
    /// build. Neither a success nor a failure.
    Unknown(String),
}

crate::common::phase_serde!(
    RunVerdict,
    "How a completed run turned out: `Succeeded` (including a no-change run) or `Failed`. Closed enum."
);

impl PhaseLabel for RunVerdict {
    const ALL: &'static [Self] = &[Self::Succeeded, Self::Failed];
    fn label(&self) -> &str {
        match self {
            Self::Succeeded => "Succeeded",
            Self::Failed => "Failed",
            Self::Unknown(s) => s,
        }
    }
    fn unknown(raw: String) -> Self {
        Self::Unknown(raw)
    }
}
