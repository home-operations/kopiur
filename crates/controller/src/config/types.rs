//! The typed config values: install scope, leader-election settings and lease
//! timings, and the mover RBAC/pull-policy closed sets.

use super::ConfigError;

/// Which namespaces the controller watches — the install scope, as an enum
/// end-to-end (the type-safety thesis): every watch-building site `match`es
/// this, so a namespaced install structurally cannot register the cluster-wide
/// (Role-RBAC-forbidden) watches that used to leave it silently inert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchScope {
    /// Watch every namespace and reconcile `ClusterRepository`
    /// (`installScope: cluster`, ClusterRole RBAC). Also the default for
    /// off-chart runs, matching the pre-flag behavior.
    Cluster,
    /// Watch exactly this namespace; skip cluster-scoped kinds
    /// (`installScope: namespaced`, Role RBAC).
    Namespaced(String),
}

/// Resolved leader-election settings (present only when `--leader-elect`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaderElection {
    /// Name of the `coordination.k8s.io/v1` Lease.
    pub lease_name: String,
    /// Namespace the Lease lives in (the operator's own namespace).
    pub namespace: String,
    /// Protocol timings. Defaults match client-go; see [`LeaseTimings`].
    pub timings: LeaseTimings,
}

/// The four leader-election durations, kept together because they are only
/// meaningful as a set — the no-split-brain property is a relationship BETWEEN
/// them, not a property of any one.
///
/// Configurable because a congested control plane is a cluster property, not a
/// Kopiur one: an operator on a cluster where a 10s renew window is genuinely
/// too tight should be able to widen it without a rebuild (#319). Validated by
/// [`LeaseTimings::validate`] at startup, so no combination that could
/// split-brain is reachable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaseTimings {
    /// How long a held Lease is honored without an observed change before
    /// another replica may claim it.
    pub lease_duration: std::time::Duration,
    /// The renew WINDOW — a budget for a whole round of attempts.
    pub renew_deadline: std::time::Duration,
    /// Cadence between SUCCESSFUL renew rounds (outside the window).
    pub renew_period: std::time::Duration,
    /// Retry cadence inside a renew window, and the standby poll interval.
    pub retry_period: std::time::Duration,
}

/// Ceiling on [`LeaseTimings::lease_duration`]. Generous — 5 minutes is already
/// far beyond any sane election — while keeping the published
/// `leaseDurationSeconds` well inside `i32`, which is the type the Lease API
/// uses and which an unchecked cast would wrap.
pub const MAX_LEASE_DURATION: std::time::Duration = std::time::Duration::from_secs(300);

impl Default for LeaseTimings {
    fn default() -> Self {
        Self {
            lease_duration: crate::leader::LEASE_DURATION,
            renew_deadline: crate::leader::RENEW_DEADLINE,
            renew_period: crate::leader::RENEW_PERIOD,
            retry_period: crate::leader::RETRY_PERIOD,
        }
    }
}

impl LeaseTimings {
    /// Reject any set that could let two replicas both believe they lead.
    ///
    /// The load-bearing check is the first one: worst-case abdication is one
    /// full `renew_period` sleep plus one full `renew_deadline` window, and that
    /// sum — not `renew_deadline` alone — must land inside `lease_duration`.
    /// Getting exactly this wrong is what #319 was.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let worst_case = self.renew_period + self.renew_deadline;
        if worst_case >= self.lease_duration {
            return Err(ConfigError::LeaseTimings(format!(
                "renewPeriod ({:?}) + renewDeadline ({:?}) = {:?} must be less than \
                 leaseDuration ({:?}), or a standby may take the Lease while this replica is \
                 still reconciling",
                self.renew_period, self.renew_deadline, worst_case, self.lease_duration
            )));
        }
        if self.retry_period >= self.renew_deadline {
            return Err(ConfigError::LeaseTimings(format!(
                "retryPeriod ({:?}) must be less than renewDeadline ({:?}) so a renew window \
                 allows more than one attempt",
                self.retry_period, self.renew_deadline
            )));
        }
        if self.renew_period.is_zero() || self.retry_period.is_zero() {
            return Err(ConfigError::LeaseTimings(
                "renewPeriod and retryPeriod must be non-zero".to_string(),
            ));
        }
        // Absolute ceiling, not just a relationship. `leaseDurationSeconds` is
        // an i32 on the wire, so an absurd value would silently WRAP to a
        // negative or unrelated duration when serialized — the Lease would then
        // advertise expiry semantics different from the ones this process
        // enforces. Reject it loudly here instead. The bound is also just
        // sanity: leader election measured in hours means a failover takes
        // hours, which no deployment wants.
        if self.lease_duration > MAX_LEASE_DURATION {
            return Err(ConfigError::LeaseTimings(format!(
                "leaseDuration ({:?}) exceeds the {:?} maximum",
                self.lease_duration, MAX_LEASE_DURATION
            )));
        }
        Ok(())
    }
}

/// `roleRef.kind` for the minted mover `RoleBinding`. A closed two-value set,
/// so it is an enum end-to-end (the type-safety thesis): an invalid chart value
/// fails at startup with an actionable message instead of producing a
/// RoleBinding the API server rejects on every mint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleKind {
    /// One shared mover ClusterRole, bound per workload namespace (cluster install).
    ClusterRole,
    /// A mover Role in the operator's namespace (namespaced install).
    Role,
}

impl RoleKind {
    /// The `roleRef.kind` string stamped into the RoleBinding.
    pub fn as_str(self) -> &'static str {
        match self {
            RoleKind::ClusterRole => "ClusterRole",
            RoleKind::Role => "Role",
        }
    }
}

impl std::str::FromStr for RoleKind {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ClusterRole" => Ok(RoleKind::ClusterRole),
            "Role" => Ok(RoleKind::Role),
            _ => Err(ConfigError::InvalidRoleKind { value: s.into() }),
        }
    }
}

/// `imagePullPolicy` for mover `Job` pods — the closed set Kubernetes accepts,
/// as an enum end-to-end (the type-safety thesis): an invalid chart value fails
/// at startup with an actionable message instead of minting Jobs the API server
/// rejects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullPolicy {
    /// Pull on every pod start.
    Always,
    /// Pull only when the image is not already present on the node.
    IfNotPresent,
    /// Never pull; the image must already be present on the node.
    Never,
}

impl PullPolicy {
    /// The `imagePullPolicy` string stamped into the mover Job's pod spec.
    pub fn as_str(self) -> &'static str {
        match self {
            PullPolicy::Always => "Always",
            PullPolicy::IfNotPresent => "IfNotPresent",
            PullPolicy::Never => "Never",
        }
    }
}

impl std::str::FromStr for PullPolicy {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "Always" => Ok(PullPolicy::Always),
            "IfNotPresent" => Ok(PullPolicy::IfNotPresent),
            "Never" => Ok(PullPolicy::Never),
            _ => Err(ConfigError::InvalidPullPolicy { value: s.into() }),
        }
    }
}

/// The `imagePullPolicy` the controller stamps on mover `Job` pods: the
/// explicitly configured policy when set, else `IfNotPresent` when the mover
/// image itself was explicitly configured (a pinned — e.g. locally-loaded kind
/// e2e — image must not be re-pulled), else `None` (the cluster default).
///
/// Pure over its inputs so the decision is unit-tested; reconcilers reach it
/// via [`crate::context::Context::mover_pull_policy`].
pub fn effective_mover_pull_policy(
    explicit: Option<PullPolicy>,
    image_overridden: bool,
) -> Option<&'static str> {
    explicit
        .map(PullPolicy::as_str)
        .or_else(|| image_overridden.then_some(PullPolicy::IfNotPresent.as_str()))
}
