//! `spec.seed` failures (issue #380) as reported by the bootstrap mover.

/// Which `spec.seed` failure the mover reported (issue #380).
///
/// A closed enum over the mover's seed sentinel classes rather than the raw
/// string, so the reason, the remediation action and — critically — the retry
/// routing are decided by exhaustive `match`es a new class cannot compile past.
/// [`from_class`](Self::from_class) is the single place the wire label is
/// interpreted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedFailure {
    /// [`kopiur_mover::bootstrap::SEED_SOURCE_NOT_FOUND_CLASS`] — the seed
    /// source answered but holds no kopia repository.
    SourceNotFound,
    /// [`kopiur_mover::bootstrap::SEED_SOURCE_EMPTY_CLASS`] — the source is a
    /// repository but holds zero snapshots and `allowEmptySource` is `false`.
    SourceEmpty,
    /// [`kopiur_mover::bootstrap::SEED_INCOMPLETE_CLASS`] — a migrate-mode
    /// post-verify found snapshots missing at the destination.
    Incomplete,
    /// [`kopiur_mover::bootstrap::SEED_LEFT_EMPTY_CLASS`] — a seed was armed
    /// and the repository ended the run holding zero snapshots.
    LeftEmpty,
}

impl SeedFailure {
    /// Interpret a mover `FailureBlock::kopia_error_class` label, or `None`
    /// when it is not a seed sentinel. The round trip against
    /// [`Self::reason`] is pinned by
    /// `io::tests::every_seed_class_maps_to_a_typed_failure`.
    pub fn from_class(class: &str) -> Option<Self> {
        use kopiur_mover::bootstrap as mb;
        match class {
            c if c == mb::SEED_SOURCE_NOT_FOUND_CLASS => Some(Self::SourceNotFound),
            c if c == mb::SEED_SOURCE_EMPTY_CLASS => Some(Self::SourceEmpty),
            c if c == mb::SEED_INCOMPLETE_CLASS => Some(Self::Incomplete),
            c if c == mb::SEED_LEFT_EMPTY_CLASS => Some(Self::LeftEmpty),
            _ => None,
        }
    }

    /// The machine-readable `reason` shared by the `Bootstrapped=False` and
    /// `Seeded=False` conditions, the Warning Event and the structural-gate
    /// registry. Byte-identical to the mover's own class label — pinned by
    /// `io::tests::every_seed_class_maps_to_a_typed_failure_and_routes_by_retryability`,
    /// which is the only crate that sees both sides. Sourced from
    /// `kopiur_api::consts` rather than the mover so `kopiur_api::gates` can
    /// register the same strings. Exhaustive.
    pub fn reason(self) -> &'static str {
        use kopiur_api::consts as c;
        match self {
            Self::SourceNotFound => c::SEED_SOURCE_NOT_FOUND_REASON,
            Self::SourceEmpty => c::SEED_SOURCE_EMPTY_REASON,
            Self::Incomplete => c::SEED_INCOMPLETE_REASON,
            Self::LeftEmpty => c::SEED_LEFT_EMPTY_REASON,
        }
    }

    /// The remediation hint. The two SOURCE-side failures ask the user to look
    /// at `spec.seed.from`; the two INTERRUPTED-copy failures are ones kopiur
    /// resumes by itself, so their action says to let it (and to give it room).
    /// Exhaustive.
    pub fn action(self) -> &'static str {
        match self {
            Self::SourceNotFound | Self::SourceEmpty => crate::consts::CHECK_SEED_SOURCE_ACTION,
            Self::Incomplete | Self::LeftEmpty => crate::consts::AWAIT_SEED_RESUME_ACTION,
        }
    }
}

/// The stable, actionable condition/Event message for the mover-skew guard
/// ([`BootstrapFailure::SeedMoverTooOld`](super::BootstrapFailure::SeedMoverTooOld)). Pure so
/// its exact text is asserted; volatile-free so the guarded status write stays a no-op across
/// repeats.
pub fn seed_mover_too_old_message() -> String {
    "The mover image is too old for spec.seed: it ignored the seed and created an empty \
     repository, so kopiur will not mark it Ready. Fix: upgrade the mover image (Helm \
     `mover.image.tag` or `KOPIUR_MOVER_IMAGE`) to the controller version, delete the empty \
     repository at the backend, then `kubectl -n <namespace> delete job <repository>-discovery`."
        .to_string()
}
