//! [`RepositoryKind`]: which repository CRD a consumer CR references, and its
//! one rendering ([`RepositoryKind::kind_str`]) / parsing
//! ([`RepositoryKind::from_kind_str`]) pair.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Which kind of repository a consumer CR references (`Repository` or `ClusterRepository`).
///
/// ```
/// use kopiur_api::common::RepositoryKind;
///
/// // Defaults to the namespaced `Repository`, so a same-namespace ref needs no `kind`.
/// assert_eq!(RepositoryKind::default(), RepositoryKind::Repository);
/// // Serializes to the bare CRD kind name (no payload — a plain string).
/// assert_eq!(
///     serde_json::to_value(RepositoryKind::ClusterRepository).unwrap(),
///     "ClusterRepository"
/// );
/// ```
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum RepositoryKind {
    /// The namespaced `Repository` CRD; the default when `kind` is omitted.
    #[default]
    Repository,
    /// The cluster-scoped `ClusterRepository` CRD; namespace is meaningless for it.
    ClusterRepository,
}

impl RepositoryKind {
    /// The CRD kind name, for messages and status rendering. Exhaustive, so a
    /// new repository kind cannot compile until its label is decided.
    ///
    /// ```
    /// use kopiur_api::common::RepositoryKind;
    ///
    /// assert_eq!(RepositoryKind::Repository.kind_str(), "Repository");
    /// assert_eq!(RepositoryKind::ClusterRepository.kind_str(), "ClusterRepository");
    /// ```
    pub fn kind_str(self) -> &'static str {
        match self {
            RepositoryKind::Repository => "Repository",
            RepositoryKind::ClusterRepository => "ClusterRepository",
        }
    }

    /// Every variant, in declaration order. The single table [`Self::from_kind_str`]
    /// parses against; a unit test matches exhaustively over the enum so a new
    /// variant cannot compile until it is listed here.
    pub const ALL: [RepositoryKind; 2] = [
        RepositoryKind::Repository,
        RepositoryKind::ClusterRepository,
    ];

    /// Parse a CRD kind name (an owner reference's `kind`, an AdmissionRequest
    /// kind) back into a [`RepositoryKind`] — the inverse of [`Self::kind_str`].
    /// `None` for any other kind, so callers must decide explicitly what a
    /// non-repository kind means instead of silently treating it as one.
    ///
    /// ```
    /// use kopiur_api::common::RepositoryKind;
    ///
    /// assert_eq!(
    ///     RepositoryKind::from_kind_str("ClusterRepository"),
    ///     Some(RepositoryKind::ClusterRepository)
    /// );
    /// assert_eq!(RepositoryKind::from_kind_str("Snapshot"), None);
    /// ```
    pub fn from_kind_str(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.kind_str() == s)
    }
}
