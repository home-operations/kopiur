//! The repository lifecycle phase.

/// Lifecycle phase of a repository. A freshly admitted CR starts in `Pending`.
///
/// ```
/// use kopiur_api::repository::RepositoryPhase;
///
/// assert_eq!(serde_json::to_value(RepositoryPhase::Ready).unwrap(), "Ready");
/// // An unrecognized phase from a newer operator decodes instead of erroring.
/// let p: RepositoryPhase = serde_json::from_value(serde_json::json!("Upgrading")).unwrap();
/// assert_eq!(p, RepositoryPhase::Unknown("Upgrading".into()));
/// assert_eq!(serde_json::to_value(&p).unwrap(), "Upgrading");
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum RepositoryPhase {
    /// Accepted by the API server but not yet reconciled.
    #[default]
    Pending,
    /// Connecting to (or creating) the kopia repository.
    Initializing,
    /// Connected and healthy.
    Ready,
    /// Temporarily not fully operational, and self-healing: a retryable
    /// bootstrap/connect failure is being retried, or the backend health probe
    /// exceeded its `failureThreshold` (the circuit breaker is open — backups
    /// and replication are paused until a re-connect succeeds; maintenance
    /// still runs for an already-bootstrapped repository unless the backend is
    /// confirmed unreachable or the repository vanished, because index
    /// compaction is often the cure). See the `BackendReachable` and `Ready`
    /// conditions for the cause.
    Degraded,
    /// Connect/create failed; see conditions for the actionable reason.
    Failed,
    /// A phase string this build does not recognize (newer operator, or legacy
    /// stored data). Decode-compat only — hidden from the CRD schema, never
    /// produced by this build. Never treated as `Ready`: consumers that gate on
    /// "is the repository usable" must hold, not proceed.
    Unknown(String),
}

crate::common::phase_serde!(
    RepositoryPhase,
    "Lifecycle phase of a repository. A freshly admitted CR starts in `Pending`."
);

impl crate::common::PhaseLabel for RepositoryPhase {
    const ALL: &'static [Self] = &[
        Self::Pending,
        Self::Initializing,
        Self::Ready,
        Self::Degraded,
        Self::Failed,
    ];
    fn label(&self) -> &str {
        match self {
            Self::Pending => "Pending",
            Self::Initializing => "Initializing",
            Self::Ready => "Ready",
            Self::Degraded => "Degraded",
            Self::Failed => "Failed",
            Self::Unknown(s) => s,
        }
    }
    fn unknown(raw: String) -> Self {
        Self::Unknown(raw)
    }
}
