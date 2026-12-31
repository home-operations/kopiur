//! The list's query string: parsing `?repository=`, `?phase=`, `?origin=`,
//! label and name filters into a [`ParsedFilter`], and applying it.

use std::sync::Arc;

use serde::Deserialize;

use kopiur_api::common::RepositoryKind;
use kopiur_api::{Origin, Snapshot, SnapshotPhase};
use kopiur_ops::snapshots::{
    RepoFilter, SnapshotListFilter, matches_filter, matches_repository, newest_first,
    resolve_repo_filter_for,
};

use crate::AppState;
use crate::api::problem::{ApiError, problem};
use crate::api::{RepositoryKindPath, ops_ctx};

/// The snapshot table's query string.
///
/// `repository`, `policy`, `origin` and `phase` each take a comma-separated
/// list and match a row holding **any** of the values; different parameters
/// still all have to match. A comma never appears in a Kubernetes name, a
/// phase or an origin, so the separator cannot collide with a value.
///
/// `deny_unknown_fields`: with nine optional parameters, a mistyped one is the
/// likeliest mistake a caller makes, and silently ignoring it would return a
/// wider set than was asked for — a snapshots table showing another
/// repository's rows under this repository's heading.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SnapshotQuery {
    /// Only snapshots in these repositories. Each entry is either qualified,
    /// in the form rows display a repository (`Repository/media/nas`,
    /// `ClusterRepository/shared`), or a bare name resolved with
    /// `repositoryKind` and `repositoryNamespace`.
    #[serde(default)]
    pub repository: Option<String>,
    /// Which repository CRD a bare `repository` entry names; defaults to
    /// `repository`.
    #[serde(default)]
    pub repository_kind: Option<RepositoryKindPath>,
    /// The namespace a bare `Repository` entry lives in; ignored for a
    /// `ClusterRepository`.
    #[serde(default)]
    pub repository_namespace: Option<String>,
    /// Only snapshots produced from these `SnapshotPolicy` names.
    #[serde(default)]
    pub policy: Option<String>,
    /// Only snapshots with these origins, as the wire values
    /// (`scheduled`/`manual`/`discovered`/`adopted`/`replicated`).
    #[serde(default)]
    pub origin: Option<String>,
    /// Only snapshots in these phases, as the wire view names
    /// (`succeeded`, `failed`, …) plus `unknown` for one this build does not
    /// recognize and for a snapshot with no phase yet.
    #[serde(default)]
    pub phase: Option<String>,
    /// Restrict to this namespace; absent lists cluster-wide.
    #[serde(default)]
    pub namespace: Option<String>,
    /// Only snapshots whose name contains this text, case-insensitively and
    /// literally. Empty or whitespace-only is no filter.
    #[serde(default)]
    pub q: Option<String>,
    /// Index of the first row to return.
    #[serde(default)]
    pub offset: Option<usize>,
    /// Maximum rows to return; clamped to [`MAX_LIMIT`].
    ///
    /// [`MAX_LIMIT`]: super::MAX_LIMIT
    #[serde(default)]
    pub limit: Option<usize>,
    /// The column to order by before paging, `-` in front for descending
    /// (`-size`); absent is newest run first. See [`super::snapshot_sort`].
    ///
    /// [`super::snapshot_sort`]: crate::api::snapshot_sort
    #[serde(default)]
    pub sort: Option<String>,
}

/// The filters [`filter_rows`] applies, already parsed.
///
/// Separate from [`SnapshotQuery`] because parsing can fail with a 400 and
/// filtering cannot — once this exists, every remaining decision is total.
///
/// # Why the label filters are applied client-side
///
/// Each policy and origin is matched as exactly the `kopiur_ops::SnapshotListFilter`
/// the CLI builds from `--policy`/`--origin`, and the CLI hands that to the apiserver as a label
/// selector. This API cannot: reads go through [`crate::cache::Source`], whose
/// cache arm answers from reflector stores that hold whole kinds and have no
/// selector to push anywhere. So the same filter is evaluated here instead, by
/// [`matches_filter`] — the client-side twin of `label_selector`, which reads
/// the same two labels, with a test in `kopiur_ops` pinning the two against each
/// other. The alternative, re-deriving "is this the right policy?" locally, is
/// what let this endpoint filter origin on `status.origin` while the CLI
/// filtered it on the label.
#[derive(Debug, Clone, Default)]
pub struct ParsedFilter {
    /// The resolved repositories; a row in any of them matches, and none is no
    /// filter. Not a label filter: a produced snapshot records its repository
    /// in status, not in a label.
    pub repositories: Vec<RepoFilter>,
    /// The policies; a row from any of them matches, and none is no filter.
    pub policies: Vec<String>,
    /// The origins, likewise.
    pub origins: Vec<Origin>,
    /// The phases to match, likewise. Not a label filter either — the phase
    /// lives in status, so the CLI cannot select on it server-side and neither
    /// can this.
    pub phases: Vec<PhaseFilter>,
    /// Lowercased name substring, already trimmed; see [`name_filter`].
    pub name: Option<String>,
}

/// **Pure.** The `?q=` search as a filter: trimmed and lowercased, `None` when
/// there is nothing to search for. Matched literally — `%` is a character, not
/// a wildcard — because a name search should find the name typed.
pub fn name_filter(q: Option<&str>) -> Option<String> {
    q.map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase)
}

/// A phase the caller asked for.
///
/// `Unknown` is its own variant rather than a `SnapshotPhase::Unknown(String)`
/// because the caller is asking "show me everything whose state is not known",
/// not "show me the phase literally spelled `unknown`".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhaseFilter {
    /// One canonical phase.
    Exactly(SnapshotPhase),
    /// A phase this build does not recognize, or no phase at all.
    Unrecognized,
}

/// **Pure.** Parse a `?phase=` value.
///
/// The accepted values are the wire view's own camelCase names, so the string
/// the SPA received in a row is the string it can send back as a filter.
/// Exhaustive over [`SnapshotPhase`], so a new phase becomes filterable the
/// moment it is declared rather than silently matching nothing.
pub fn parse_phase(value: &str) -> Option<PhaseFilter> {
    if value == "unknown" {
        return Some(PhaseFilter::Unrecognized);
    }
    let phase = match value {
        "pending" => SnapshotPhase::Pending,
        "running" => SnapshotPhase::Running,
        "succeeded" => SnapshotPhase::Succeeded,
        "failed" => SnapshotPhase::Failed,
        "deleting" => SnapshotPhase::Deleting,
        "discovered" => SnapshotPhase::Discovered,
        "unchanged" => SnapshotPhase::Unchanged,
        _other => return None,
    };
    Some(PhaseFilter::Exactly(phase))
}

/// **Pure.** Whether a snapshot's phase satisfies the filter. Exhaustive over
/// both the filter and the phase. No phase at all is `Unrecognized` too: nothing
/// is known about that snapshot, and the overview counts it as unknown.
fn phase_matches(snap: &Snapshot, filter: &PhaseFilter) -> bool {
    let actual = snap.status.as_ref().and_then(|s| s.phase.as_ref());
    match filter {
        PhaseFilter::Exactly(wanted) => actual == Some(wanted),
        PhaseFilter::Unrecognized => match actual {
            None | Some(SnapshotPhase::Unknown(_)) => true,
            Some(
                SnapshotPhase::Pending
                | SnapshotPhase::Running
                | SnapshotPhase::Succeeded
                | SnapshotPhase::Failed
                | SnapshotPhase::Deleting
                | SnapshotPhase::Discovered
                | SnapshotPhase::Unchanged,
            ) => false,
        },
    }
}

/// **Pure.** The values of a comma-separated list parameter: trimmed, blanks
/// dropped, each kept once in the order given. Absent is the empty list.
pub fn list_values(value: Option<&str>) -> Vec<&str> {
    let mut values: Vec<&str> = Vec::new();
    for value in value.unwrap_or_default().split(',').map(str::trim) {
        if !value.is_empty() && !values.contains(&value) {
            values.push(value);
        }
    }
    values
}

/// One `?repository=` entry, before it is resolved against the cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoEntry<'a> {
    /// `Repository/<namespace>/<name>`.
    Namespaced {
        /// Where the `Repository` lives.
        namespace: &'a str,
        /// Its name.
        name: &'a str,
    },
    /// `ClusterRepository/<name>`.
    Cluster {
        /// Its name.
        name: &'a str,
    },
    /// A bare name, located by `repositoryKind`/`repositoryNamespace`.
    Bare(&'a str),
}

/// **Pure.** Parse one `?repository=` entry. The qualified forms are the ones
/// `SnapshotRow.repository` carries, so a row's repository can be sent back as
/// a filter as it is; `None` for anything else with a `/` in it.
pub fn parse_repo_entry(entry: &str) -> Option<RepoEntry<'_>> {
    let parts: Vec<&str> = entry.split('/').collect();
    match parts.as_slice() {
        [name] => Some(RepoEntry::Bare(name)),
        ["Repository", namespace, name] if !namespace.is_empty() && !name.is_empty() => {
            Some(RepoEntry::Namespaced { namespace, name })
        }
        ["ClusterRepository", name] if !name.is_empty() => Some(RepoEntry::Cluster { name }),
        _ => None,
    }
}

/// **Pure.** Whether a snapshot came from any of `policies` and has any of
/// `origins` — each value matched by the CLI's own [`matches_filter`].
fn labels_match(snap: &Snapshot, policies: &[String], origins: &[Origin]) -> bool {
    let policy_ok = policies.is_empty()
        || policies.iter().any(|policy| {
            matches_filter(
                snap,
                &SnapshotListFilter {
                    policy: Some(policy.clone()),
                    origin: None,
                },
            )
        });
    let origin_ok = origins.is_empty()
        || origins.iter().any(|origin| {
            matches_filter(
                snap,
                &SnapshotListFilter {
                    policy: None,
                    origin: Some(*origin),
                },
            )
        });
    policy_ok && origin_ok
}

/// **Pure.** Apply every parsed filter, newest run first.
pub fn filter_rows(snapshots: &[Arc<Snapshot>], filter: &ParsedFilter) -> Vec<Arc<Snapshot>> {
    let mut kept: Vec<Arc<Snapshot>> = snapshots
        .iter()
        .filter(|s| {
            filter.repositories.is_empty()
                || filter.repositories.iter().any(|r| matches_repository(s, r))
        })
        .filter(|s| labels_match(s, &filter.policies, &filter.origins))
        .filter(|s| filter.phases.is_empty() || filter.phases.iter().any(|p| phase_matches(s, p)))
        .filter(|s| {
            filter.name.as_ref().is_none_or(|needle| {
                s.metadata
                    .name
                    .as_deref()
                    .is_some_and(|name| name.to_lowercase().contains(needle.as_str()))
            })
        })
        .cloned()
        .collect();
    // Newest run first; ties never swap places between polls.
    kept.sort_by(|a, b| newest_first(a, b));
    kept
}

/// Turn the query string into a filter, resolving the repository against the
/// cluster (its UID is what discovered snapshots carry as a label).
pub(super) async fn parse_query(
    app: &AppState,
    client: kube::Client,
    q: &SnapshotQuery,
) -> Result<ParsedFilter, ApiError> {
    let mut repositories = Vec::new();
    for entry in list_values(q.repository.as_deref()) {
        let (name, kind, namespace) =
            match parse_repo_entry(entry).ok_or_else(|| bad_repository(entry))? {
                RepoEntry::Namespaced { namespace, name } => {
                    (name, RepositoryKind::Repository, namespace)
                }
                RepoEntry::Cluster { name } => (name, RepositoryKind::ClusterRepository, ""),
                RepoEntry::Bare(name) => {
                    let kind = q
                        .repository_kind
                        .unwrap_or(RepositoryKindPath::Repository)
                        .kind();
                    // A bare name lives where the caller says, else in the
                    // listing's namespace: on a cluster-wide list it would
                    // otherwise resolve against the operator's namespace, which is
                    // almost never where the repository is.
                    let namespace = match kind {
                        RepositoryKind::Repository => q
                            .repository_namespace
                            .as_deref()
                            .or(q.namespace.as_deref())
                            .ok_or_else(repository_namespace_required)?,
                        RepositoryKind::ClusterRepository => "",
                    };
                    (name, kind, namespace)
                }
            };
        let ctx = ops_ctx(&app.cfg, client.clone(), Some(namespace));
        repositories.push(
            resolve_repo_filter_for(
                &ctx,
                name,
                kind,
                match kind {
                    RepositoryKind::Repository => Some(namespace),
                    RepositoryKind::ClusterRepository => None,
                },
            )
            .await?,
        );
    }

    let origins = list_values(q.origin.as_deref())
        .into_iter()
        .map(|value| Origin::parse(value).ok_or_else(|| bad_origin(value)))
        .collect::<Result<Vec<_>, _>>()?;
    let phases = list_values(q.phase.as_deref())
        .into_iter()
        .map(|value| parse_phase(value).ok_or_else(|| bad_phase(value)))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(ParsedFilter {
        repositories,
        policies: list_values(q.policy.as_deref())
            .into_iter()
            .map(str::to_string)
            .collect(),
        origins,
        phases,
        name: name_filter(q.q.as_deref()),
    })
}

/// The 400 for a `?repository=` with nowhere to look it up.
pub(super) fn repository_namespace_required() -> ApiError {
    problem(
        400,
        "repository-namespace-required",
        "Filtering by a namespaced Repository needs to know which namespace it is in.",
        "Two namespaces may each hold a Repository with that name.",
        "add ?repositoryNamespace=<namespace>, or ?repositoryKind=cluster-repository for a \
         ClusterRepository",
    )
}

/// The 400 for an origin nothing produces.
pub(super) fn bad_origin(value: &str) -> ApiError {
    problem(
        400,
        "invalid-filter",
        format!("`{value}` is not a snapshot origin."),
        "It is not a value snapshots carry.",
        "use one of scheduled, manual, discovered, adopted or replicated",
    )
}

/// The 400 for a repository entry in neither accepted form.
fn bad_repository(value: &str) -> ApiError {
    problem(
        400,
        "invalid-filter",
        format!("`{value}` is not a repository this filter can read."),
        "A repository is named bare, or qualified the way rows show it.",
        "use a name, Repository/<namespace>/<name>, or ClusterRepository/<name>",
    )
}

/// The 400 for a phase nothing produces.
pub(super) fn bad_phase(value: &str) -> ApiError {
    problem(
        400,
        "invalid-filter",
        format!("`{value}` is not a snapshot phase."),
        "It is not a value snapshots carry.",
        "use one of pending, running, succeeded, failed, deleting, discovered, unchanged, or \
         unknown (no phase yet, or one this UI does not recognize)",
    )
}
