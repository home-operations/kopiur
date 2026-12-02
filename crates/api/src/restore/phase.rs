//! The restore and per-claim lifecycle phases.

/// Lifecycle phase of a restore.
///
/// ```
/// use kopiur_api::RestorePhase;
///
/// assert_eq!(serde_json::to_value(RestorePhase::Restoring).unwrap(), "Restoring");
/// // An unrecognized phase from a newer operator decodes instead of erroring.
/// let p: RestorePhase = serde_json::from_value(serde_json::json!("Staging")).unwrap();
/// assert_eq!(p, RestorePhase::Unknown("Staging".into()));
/// assert_eq!(serde_json::to_value(&p).unwrap(), "Staging");
/// assert!(!p.is_terminal());
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum RestorePhase {
    /// Admitted but not yet acted on; the default initial phase.
    #[default]
    Pending,
    /// Resolving the source to a concrete snapshot and pinning it to status.
    Resolving,
    /// The mover `Job` is actively writing data into the target.
    Restoring,
    /// The restore finished successfully.
    Completed,
    /// The restore terminally failed; see `conditions` for the reason.
    Failed,
    /// A phase string this build does not recognize (newer operator, or legacy
    /// stored data). Decode-compat only — hidden from the CRD schema, never
    /// produced by this build, never terminal.
    Unknown(String),
}

crate::common::phase_serde!(RestorePhase, "Lifecycle phase of a restore.");

impl RestorePhase {
    /// Whether this phase is **terminal**: the restore reached an end state and
    /// the operator will do no further work on it of its own accord.
    ///
    /// `Pending`, `Resolving`, and `Restoring` are all in-flight — including a
    /// `Pending` restore parked on a structural gate (see
    /// [`crate::gates::STRUCTURAL_GATES`]), which never progresses but is
    /// emphatically not finished. A `Restore` has no deletion phase of its own,
    /// so unlike `SnapshotPhase` there is no wedged-finalizer case to exclude.
    ///
    /// Pure + exhaustive so the single definition lives in one tested place.
    ///
    /// ```
    /// use kopiur_api::RestorePhase;
    ///
    /// assert!(RestorePhase::Completed.is_terminal());
    /// assert!(RestorePhase::Failed.is_terminal());
    /// assert!(!RestorePhase::Pending.is_terminal());
    /// assert!(!RestorePhase::Resolving.is_terminal());
    /// assert!(!RestorePhase::Restoring.is_terminal());
    /// assert!(!RestorePhase::Unknown("Staging".into()).is_terminal());
    /// ```
    pub fn is_terminal(&self) -> bool {
        match self {
            Self::Completed | Self::Failed => true,
            Self::Pending | Self::Resolving | Self::Restoring => false,
            // Conservative surface-it policy: a phase this build cannot
            // interpret is never reported as finished, so a newer operator's
            // in-flight restore stays visible to an older CLI/reconciler.
            Self::Unknown(_) => false,
        }
    }

    /// Whether this phase is the **decode sentinel** — a value the running build
    /// cannot interpret, kept verbatim by [`Unknown`](Self::Unknown) instead of
    /// failing the whole typed `list()`/watch (#359, defect 3).
    ///
    /// Same narrow contract as [`SnapshotPhase::is_unknown`](crate::SnapshotPhase::is_unknown):
    /// `true` means only "this string is not a phase this binary knows". A
    /// canonical variant added later is not the sentinel, which is why the
    /// `match` is written out exhaustively rather than left as a `matches!`.
    ///
    /// ```
    /// use kopiur_api::RestorePhase;
    ///
    /// assert!(RestorePhase::Unknown("Staging".into()).is_unknown());
    /// assert!(!RestorePhase::Completed.is_unknown());
    /// assert!(!RestorePhase::Failed.is_unknown());
    /// ```
    pub fn is_unknown(&self) -> bool {
        match self {
            Self::Unknown(_) => true,
            Self::Pending | Self::Resolving | Self::Restoring | Self::Completed | Self::Failed => {
                false
            }
        }
    }
}

impl crate::common::PhaseLabel for RestorePhase {
    const ALL: &'static [Self] = &[
        Self::Pending,
        Self::Resolving,
        Self::Restoring,
        Self::Completed,
        Self::Failed,
    ];
    fn label(&self) -> &str {
        match self {
            Self::Pending => "Pending",
            Self::Resolving => "Resolving",
            Self::Restoring => "Restoring",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::Unknown(s) => s,
        }
    }
    fn unknown(raw: String) -> Self {
        Self::Unknown(raw)
    }
}

/// Lifecycle phase of ONE claiming PVC of a populator `Restore` (#443).
///
/// Deliberately a separate closed enum from [`RestorePhase`]: a claim has states
/// the Restore does not (`Rebinding`, `AlreadyBound`), and the Restore-level
/// phase is the AGGREGATE over these. Named `*Phase` on purpose, so
/// `cargo xtask check-phases` polices every branch on it.
///
/// ```
/// use kopiur_api::RestoreClaimPhase;
///
/// assert_eq!(serde_json::to_value(RestoreClaimPhase::Populating).unwrap(), "Populating");
/// // An unrecognized phase from a newer operator decodes instead of erroring.
/// let p: RestoreClaimPhase = serde_json::from_value(serde_json::json!("Staging")).unwrap();
/// assert_eq!(p, RestoreClaimPhase::Unknown("Staging".into()));
/// assert_eq!(serde_json::to_value(&p).unwrap(), "Staging");
/// assert!(!p.is_terminal());
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum RestoreClaimPhase {
    /// Observed, but nothing has run for it yet — waiting on a scheduling hint
    /// (`WaitForFirstConsumer`), on the repository, or on the source snapshot.
    #[default]
    Pending,
    /// A mover `Job` is writing this claim's prime PVC.
    Populating,
    /// The prime volume is written and its `PersistentVolume` was rebound to the
    /// claim; waiting for the PV controller to complete the bind.
    Rebinding,
    /// The claim is bound to the volume this restore populated. Terminal.
    Populated,
    /// The claim was ALREADY bound when first observed, so there was nothing to
    /// populate — a CSI volume-populator only fills an UNBOUND claim. A truthful
    /// terminal no-op (#233): no prime PVC, no mover run.
    AlreadyBound,
    /// This claim terminally failed; `reason`/`message` say why. Terminal for the
    /// CLAIM only — siblings keep going, and re-creating this claiming PVC
    /// re-arms it.
    Failed,
    /// A phase string this build does not recognize (newer operator, or legacy
    /// stored data). Decode-compat only — hidden from the CRD schema, never
    /// produced by this build, never terminal.
    Unknown(String),
}

crate::common::phase_serde!(
    RestoreClaimPhase,
    "Lifecycle phase of one claiming PVC of a populator restore."
);

impl RestoreClaimPhase {
    /// Whether this claim reached an end state and the operator will do no
    /// further work on it of its own accord.
    ///
    /// `Failed` IS terminal here, and that is what lets the fan-out stop
    /// short-circuiting the WHOLE `Restore` on `Failed`: the failure is scoped to
    /// this claim, its siblings keep going, and what re-arms it is deleting and
    /// re-creating the claiming PVC (which mints a new uid, hence a new record) —
    /// never a re-drive of the old one.
    ///
    /// Pure + exhaustive, so the single definition lives in one tested place.
    ///
    /// ```
    /// use kopiur_api::RestoreClaimPhase;
    ///
    /// assert!(RestoreClaimPhase::Populated.is_terminal());
    /// assert!(RestoreClaimPhase::AlreadyBound.is_terminal());
    /// assert!(RestoreClaimPhase::Failed.is_terminal());
    /// assert!(!RestoreClaimPhase::Pending.is_terminal());
    /// assert!(!RestoreClaimPhase::Populating.is_terminal());
    /// assert!(!RestoreClaimPhase::Rebinding.is_terminal());
    /// assert!(!RestoreClaimPhase::Unknown("Staging".into()).is_terminal());
    /// ```
    pub fn is_terminal(&self) -> bool {
        match self {
            Self::Populated | Self::AlreadyBound | Self::Failed => true,
            Self::Pending | Self::Populating | Self::Rebinding => false,
            // Conservative surface-it policy, same as `RestorePhase::is_terminal`:
            // a phase this build cannot interpret is never reported as finished.
            Self::Unknown(_) => false,
        }
    }

    /// Whether this phase is the **decode sentinel** — a value the running build
    /// cannot interpret, kept verbatim by [`Unknown`](Self::Unknown) instead of
    /// failing the whole typed `list()`/watch for the Kind.
    ///
    /// ```
    /// use kopiur_api::RestoreClaimPhase;
    ///
    /// assert!(RestoreClaimPhase::Unknown("Staging".into()).is_unknown());
    /// assert!(!RestoreClaimPhase::Populated.is_unknown());
    /// ```
    pub fn is_unknown(&self) -> bool {
        match self {
            Self::Unknown(_) => true,
            Self::Pending
            | Self::Populating
            | Self::Rebinding
            | Self::Populated
            | Self::AlreadyBound
            | Self::Failed => false,
        }
    }
}

impl crate::common::PhaseLabel for RestoreClaimPhase {
    const ALL: &'static [Self] = &[
        Self::Pending,
        Self::Populating,
        Self::Rebinding,
        Self::Populated,
        Self::AlreadyBound,
        Self::Failed,
    ];
    fn label(&self) -> &str {
        match self {
            Self::Pending => "Pending",
            Self::Populating => "Populating",
            Self::Rebinding => "Rebinding",
            Self::Populated => "Populated",
            Self::AlreadyBound => "AlreadyBound",
            Self::Failed => "Failed",
            Self::Unknown(s) => s,
        }
    }
    fn unknown(raw: String) -> Self {
        Self::Unknown(raw)
    }
}
