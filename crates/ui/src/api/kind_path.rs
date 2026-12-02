//! Which repository CRD a `{kind}` path segment or query names: the one
//! vocabulary every route that takes that segment parses.

use serde::Deserialize;

use kopiur_api::common::RepositoryKind;

/// Which repository CRD a path or query names.
///
/// A closed enum rather than a bare string so a handler cannot forget the
/// cluster-scoped case, and kebab-case on the wire because it is a URL path
/// segment.
///
/// # One vocabulary for every route that takes this segment
///
/// `GET /repositories/{kind}/{name}` and
/// `DELETE /repositories/{kind}/{name}/session` are the *same* segment in the
/// same URL shape, and they used to parse it two different ways: the read route
/// took kebab-case `cluster-repository` case-**sensitively**, the browse route
/// took `clusterrepository` case-insensitively and rejected the hyphen. The
/// segment that linked one screen was a 400 on the other, from the same row.
///
/// So there is one parser — [`RepositoryKindPath::parse`] — accepting every
/// spelling in [`REPOSITORY_KIND_PATHS`] in any case. What the API *produces* is
/// always the canonical [`RepositoryKindPath::as_path`] (`repository` /
/// `cluster-repository`), which is what `RepositorySummary.kindPath` hands the
/// SPA so it never builds the segment from `kind` itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepositoryKindPath {
    /// The namespaced `Repository` CRD.
    Repository,
    /// The cluster-scoped `ClusterRepository` CRD.
    ClusterRepository,
}

/// Every accepted spelling of the `{kind}` path segment, lower-cased.
///
/// The FIRST entry for a kind is its canonical segment — the one
/// [`RepositoryKindPath::as_path`] returns and the one every link the API mints
/// carries. The rest are tolerated because a caller round-tripping
/// `RepositorySummary.kind` (`ClusterRepository`) or hand-writing the CRD kind
/// should not earn a 400 over a hyphen.
pub const REPOSITORY_KIND_PATHS: &[(&str, RepositoryKindPath)] = &[
    ("repository", RepositoryKindPath::Repository),
    ("cluster-repository", RepositoryKindPath::ClusterRepository),
    ("clusterrepository", RepositoryKindPath::ClusterRepository),
];

impl RepositoryKindPath {
    /// The `kopiur_api` kind this path segment names. Exhaustive.
    pub fn kind(self) -> RepositoryKind {
        match self {
            Self::Repository => RepositoryKind::Repository,
            Self::ClusterRepository => RepositoryKind::ClusterRepository,
        }
    }

    /// The path segment for a `kopiur_api` kind. Exhaustive, and the inverse of
    /// [`Self::kind`], so a third repository CRD cannot compile until both
    /// directions name it.
    pub fn from_kind(kind: RepositoryKind) -> Self {
        match kind {
            RepositoryKind::Repository => Self::Repository,
            RepositoryKind::ClusterRepository => Self::ClusterRepository,
        }
    }

    /// The canonical path segment for this kind. Exhaustive.
    pub fn as_path(self) -> &'static str {
        match self {
            Self::Repository => "repository",
            Self::ClusterRepository => "cluster-repository",
        }
    }

    /// Parse one `{kind}` path segment, case-insensitively over every spelling
    /// in [`REPOSITORY_KIND_PATHS`]. `None` for anything else — never a default,
    /// because guessing `Repository` for an unreadable segment would answer
    /// about a namespaced object when the caller named the cluster-scoped one.
    pub fn parse(segment: &str) -> Option<Self> {
        let want = segment.trim().to_ascii_lowercase();
        REPOSITORY_KIND_PATHS
            .iter()
            .find(|(spelling, _)| *spelling == want)
            .map(|(_, kind)| *kind)
    }

    /// The accepted spellings, comma-separated, for a refusal. One list, so a
    /// spelling the parser accepts cannot be left out of the error that names
    /// them.
    pub fn accepted_spellings() -> String {
        REPOSITORY_KIND_PATHS
            .iter()
            .map(|(spelling, _)| *spelling)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Hand-written rather than derived, so `{kind}` is read by [`parse`] — the one
/// parser both routes share — instead of by serde's kebab-case rename, which is
/// exact-match and case-sensitive.
///
/// [`parse`]: RepositoryKindPath::parse
impl<'de> Deserialize<'de> for RepositoryKindPath {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Self::parse(&raw).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "`{raw}` is not a repository kind; expected one of {}",
                Self::accepted_spellings()
            ))
        })
    }
}
