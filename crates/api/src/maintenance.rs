//! The `Maintenance` CRD — schedules `kopia maintenance run` quick + full and
//! manages the ownership lease. At most one per repository. ADR-0001 §3.7.

use crate::common::{CredentialProjection, CronSpec, FailurePolicy, MoverSpec, RepositoryRef};
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The schedule an operator-managed `Maintenance` uses when the owning
/// `Repository`/`ClusterRepository` does not override it: quick every 6h (30m
/// jitter), full daily at 03:00 (1h jitter). Shared by the webhook (defaulting),
/// the controller (projection), and tests, so the default lives in exactly one
/// place. ADR §3.7.
///
/// ```
/// use kopiur_api::default_maintenance_schedule;
///
/// let s = default_maintenance_schedule();
/// assert_eq!(s.quick.cron, "0 */6 * * *");
/// assert_eq!(s.quick.jitter.as_deref(), Some("30m"));
/// assert_eq!(s.full.cron, "0 3 * * *");
/// assert_eq!(s.full.jitter.as_deref(), Some("1h"));
/// assert!(s.timezone.is_none());
/// ```
pub fn default_maintenance_schedule() -> MaintenanceSchedule {
    MaintenanceSchedule {
        quick: CronSpec {
            cron: "0 */6 * * *".to_string(),
            jitter: Some("30m".to_string()),
            timezone: None,
        },
        full: CronSpec {
            cron: "0 3 * * *".to_string(),
            jitter: Some("1h".to_string()),
            timezone: None,
        },
        timezone: None,
    }
}

/// Maintenance schedule and ownership lease for one `Repository`/`ClusterRepository`.
///
/// Not `Eq`: `mover` transitively embeds k8s-openapi types.
#[derive(CustomResource, Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[kube(
    group = "kopiur.home-operations.com",
    version = "v1alpha1",
    kind = "Maintenance",
    namespaced,
    status = "MaintenanceStatus",
    shortname = "kopiamaint",
    category = "kopiur",
    printcolumn = r#"{"name":"Repository","type":"string","jsonPath":".spec.repository.name"}"#,
    printcolumn = r#"{"name":"Owner","type":"string","jsonPath":".status.ownership.owner"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceSpec {
    /// Reference to the `Repository` or `ClusterRepository` to maintain.
    pub repository: RepositoryRef,
    /// quick (cheap) and full (`--full`, reclamation) maintenance crons.
    pub schedule: MaintenanceSchedule,
    /// Maintenance ownership lease holder and takeover policy.
    pub ownership: Ownership,
    /// Mover (Job pod) overrides for the maintenance run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mover: Option<MoverSpec>,
    /// How a failed maintenance run is retried and bounded (backoff, deadline).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_policy: Option<FailurePolicy>,
    /// Opt-in projection of the repository's credential Secret(s) into this run's namespace (default off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_projection: Option<CredentialProjection>,
    /// Whether this `Maintenance`'s `Ready` condition also reflects how its
    /// runs turn out. Absent means `mode: Reconciled` (runs are reported on the
    /// `LastRunSucceeded` condition but never make it un-Ready). Set
    /// `mode: RunOutcome` when a health check should gate on maintenance
    /// actually succeeding; quick and full runs count failures separately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<crate::common::ReadinessSpec>,
}

/// quick (cheap) and full (`--full`, reclamation) maintenance crons and a shared timezone.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceSchedule {
    /// Cron and jitter for `kopia maintenance run` (quick, cheap index/log work).
    pub quick: CronSpec,
    /// Cron and jitter for `kopia maintenance run --full` (content reclamation).
    pub full: CronSpec,
    /// IANA timezone both crons are evaluated in; absent means the controller default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
}

/// Inline maintenance control on a `Repository`/`ClusterRepository` (`spec.maintenance`).
///
/// Not `Eq`: `mover` transitively embeds k8s-openapi types.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryMaintenanceSpec {
    /// Whether the operator manages a `Maintenance` CR for this repository (default `true`).
    #[serde(default = "crate::common::default_true")]
    pub enabled: bool,
    /// Schedule override; absent uses the default quick-6h / full-daily schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<MaintenanceSchedule>,
    /// Mover overrides for the managed `Maintenance`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mover: Option<MoverSpec>,
    /// Failure handling (backoff/deadline) for the managed `Maintenance` run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_policy: Option<FailurePolicy>,
    /// Lease takeover policy for the managed `Maintenance` (default `Never`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover_policy: Option<TakeoverPolicy>,
    /// ClusterRepository only: namespace the managed `Maintenance` CR is created in (default the operator's namespace).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

impl Default for RepositoryMaintenanceSpec {
    /// Default-on with no overrides. `enabled` is `true` here to match the serde
    /// `default_true` so a constructed default and a deserialized `{}` agree.
    fn default() -> Self {
        Self {
            enabled: true,
            schedule: None,
            mover: None,
            failure_policy: None,
            takeover_policy: None,
            namespace: None,
        }
    }
}

mod lease;
mod manual_run;
mod status;

pub use lease::{
    LEASE_HELD_BY_OTHER_REASON, LEASE_OWNED_CONDITION, LEASE_TAKEOVER_PROMPT_REASON, LeaseAction,
    Ownership, TakeoverPolicy, kopia_lease_identity, kopia_owner_for_lease, lease_action,
    lease_held_by_other, managed_lease,
};
pub use manual_run::{ManualRunMode, ManualRunPhase, parse_run_annotations};
pub use status::{
    MaintenanceStatus, ManualRunStatus, ObservedIndexBlobs, OwnershipStatus, RunStatus,
};

#[cfg(test)]
mod tests;
