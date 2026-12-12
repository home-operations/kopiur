//! Run-outcome read models (issue #871): what a parent's `Ready` answers, how
//! its latest completed run turned out, and a policy's GitOps manual trigger.
//!
//! Shared by the policy, schedule and maintenance rows so the three kinds
//! describe the same facts in the same shape.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// View of the effective `spec.readiness.mode`: what the object's `Ready`
/// condition answers. An absent `spec.readiness` is `reconciled`, the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ReadinessModeView {
    /// `Ready` means "configured and being reconciled"; a failed run is
    /// reported (`lastRunSucceeded: false`) but never makes the object
    /// un-Ready.
    Reconciled,
    /// `Ready` also requires the runs to be succeeding: once
    /// `failureThreshold` consecutive runs have failed, `Ready` goes `False`
    /// until a later run succeeds. GitOps health checks gate on it.
    RunOutcome,
}

/// View of a completed run's verdict (`Maintenance` `status.{quick,full}.lastOutcome`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum RunVerdictView {
    /// The run succeeded (a no-change run counts).
    Succeeded,
    /// The run failed.
    Failed,
    /// A verdict this build does not recognize.
    Unknown {
        /// The verdict string exactly as the operator wrote it.
        raw: String,
    },
}

/// View of `SnapshotPolicy` `status.trigger.phase`: the lifecycle of the run a
/// `spec.trigger.manual` token requested.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum TriggerPhaseView {
    /// The token is recorded; its `Snapshot`s are not minted yet (the policy is
    /// suspended or its repositories are not Ready).
    Pending,
    /// At least one of the token's `Snapshot`s is still running.
    Running,
    /// Every one of the token's `Snapshot`s succeeded.
    Succeeded,
    /// Every `Snapshot` finished and at least one failed. Terminal for the
    /// token: retrying means setting a new one.
    Failed,
    /// A phase this build does not recognize.
    Unknown {
        /// The phase string exactly as the operator wrote it.
        raw: String,
    },
}

/// A `SnapshotPolicy`'s GitOps manual trigger: the token the spec asks for
/// beside the run the controller recorded for the newest token it observed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TriggerView {
    /// `spec.trigger.manual`: the token the spec asks for now. Absent once it
    /// is removed — the recorded run below then stays as history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested: Option<String>,
    /// `status.trigger.manual`: the token the recorded run belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed: Option<String>,
    /// True while the spec still asks for the recorded token, so the phase
    /// below is the live answer for it (and, under `readinessMode:
    /// runOutcome`, what `Ready` waits on). False when the token was removed
    /// (history), or changed and the controller has not recorded the new one
    /// yet.
    pub in_force: bool,
    /// The recorded run's phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<TriggerPhaseView>,
    /// Why the run is in that phase, as the controller wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Names of the `Snapshot`s the token's run created.
    pub snapshots: Vec<String>,
    /// RFC3339 instant the controller observed the token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_at: Option<String>,
    /// RFC3339 instant the run reached `succeeded`/`failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
}
