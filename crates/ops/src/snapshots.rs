//! Snapshot listing and inspection: the join behind `kubectl kopiur snapshots`.
//!
//! Everything here is the *data* half: which Snapshots a filter selects, in
//! what order, and the kube IO that fetches them. Rendering (tables, `-o name`,
//! humanized cells) belongs to the caller — `kubectl kopiur` draws a table, the
//! web UI draws something else, and both agree on these rows.

mod identity;

pub use identity::{
    LoginRepositories, ShownIdentity, absolute, load_login_repositories, may_be_under_login,
    repositories_to_check,
};

use chrono::{DateTime, Utc};
use kopiur_api::common::{RepositoryKind, RepositoryRef};
use kopiur_api::consts::{CONFIG_LABEL, ORIGIN_LABEL, REPOSITORY_UID_LABEL};
use kopiur_api::{ClusterRepository, Origin, Repository, Snapshot};
use kube::api::{Api, ListParams};

use crate::ctx::OpsCtx;
use crate::error::{OpsError, classify_kube};

/// A resolved `--repository` filter: the repo's identity plus its UID (which
/// discovered Snapshots carry as a dedup label).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoFilter {
    /// The repository's `metadata.uid`.
    pub uid: String,
    /// Its name, matched against `status.resolved.repository`.
    pub name: String,
    /// Repository vs ClusterRepository.
    pub kind: RepositoryKind,
    /// The namespace the Repository lives in; `None` for ClusterRepository.
    pub namespace: Option<String>,
}

/// The label-backed half of a snapshot-list query, free of any CLI parser
/// type so a web request can build the same filter a `--policy`/`--origin`
/// flag pair does. The `--repository` half is not here: it cannot be a label
/// selector (see [`label_selector`]) and resolves to a [`RepoFilter`] instead.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotListFilter {
    /// Only snapshots produced from this SnapshotPolicy.
    pub policy: Option<String>,
    /// Only snapshots with this origin.
    pub origin: Option<Origin>,
}

/// Server-side label selector for the list call. `policy` and `origin`
/// map 1:1 onto the labels the operator stamps; a repository filter cannot be
/// a selector (produced Snapshots record their repository in status, not a
/// label) so it filters client-side via [`matches_repository`].
pub fn label_selector(filter: &SnapshotListFilter) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(policy) = &filter.policy {
        // The operator stamps `label_value(policy)` (#887): identical for a
        // name that fits, a stable hash for one over 63 characters.
        parts.push(kopiur_api::naming::name_label_selector(
            CONFIG_LABEL,
            policy,
        ));
    }
    if let Some(origin) = filter.origin {
        parts.push(format!("{ORIGIN_LABEL}={}", origin.label_value()));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(","))
    }
}

/// The `SnapshotPolicy` a Snapshot was taken under, as far as the row itself
/// can say.
///
/// Two cases, because a name label is one-way past 63 characters
/// ([`kopiur_api::naming::label_value`], #887): a front end must not show a
/// hash as if it were a policy's name, nor look a policy up by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyOf<'a> {
    /// The policy's name: `spec.policyRef.name`, or a [`CONFIG_LABEL`] that is
    /// a name verbatim.
    Named(&'a str),
    /// Only a HASHED [`CONFIG_LABEL`] is left (no `spec.policyRef`), so the
    /// name cannot be recovered from the row. Carries the label value.
    HashedLabel(&'a str),
}

impl<'a> PolicyOf<'a> {
    /// The policy's name, when the row gives one.
    pub fn name(self) -> Option<&'a str> {
        match self {
            PolicyOf::Named(name) => Some(name),
            PolicyOf::HashedLabel(_) => None,
        }
    }
}

/// What a TEXT front end (`kubectl kopiur snapshots list`) prints in a policy
/// column: the name, or the label value marked `(hashed)` so it is not read,
/// copied or searched for as a name. A front end that uses the value as an
/// object reference (the console) must take [`PolicyOf::name`] instead.
impl std::fmt::Display for PolicyOf<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PolicyOf::Named(name) => f.write_str(name),
            PolicyOf::HashedLabel(label) => write!(f, "{label} (hashed)"),
        }
    }
}

/// The `SnapshotPolicy` a Snapshot was taken under, as the front ends display
/// it. **Pure.**
///
/// `spec.policyRef.name` first, the [`CONFIG_LABEL`] second. The precedence is
/// the CLI's, and it is here so it is only decided once: `kubectl kopiur
/// snapshots` and the web UI showing different policies for the same row is
/// exactly the kind of disagreement the shared ops layer exists to prevent. The
/// two sources differ only on a row whose label was rewritten without its spec
/// — an adopted snapshot mid-adoption — and the spec is what the user wrote.
///
/// `None` for a discovered snapshot that no policy claims. A label that has
/// the hashed shape is reported as [`PolicyOf::HashedLabel`], never as a name.
/// (A policy literally named in that shape reads as hashed here only on a row
/// with no `spec.policyRef`, which no kopiur writer produces.)
pub fn policy_of(snap: &Snapshot) -> Option<PolicyOf<'_>> {
    if let Some(policy_ref) = snap.spec.policy_ref.as_ref() {
        return Some(PolicyOf::Named(policy_ref.name.as_str()));
    }
    let label = snap
        .metadata
        .labels
        .as_ref()
        .and_then(|l| l.get(CONFIG_LABEL))?;
    Some(match kopiur_api::naming::has_hashed_label_shape(label) {
        true => PolicyOf::HashedLabel(label),
        false => PolicyOf::Named(label),
    })
}

/// Whether `snap` was taken under the policy named `policy`. **Pure.**
///
/// The membership test to use when the policy's NAME is known (a policy's own
/// page listing its snapshots): `spec.policyRef.name` decides when present,
/// else the [`CONFIG_LABEL`] compared against
/// [`kopiur_api::naming::label_value`] of the name — the value every writer
/// stamps. Comparing [`policy_of`] against the name instead would drop every
/// label-only row of a policy named over 63 characters, whose label is a hash.
pub fn taken_under(snap: &Snapshot, policy: &str) -> bool {
    match snap.spec.policy_ref.as_ref() {
        Some(policy_ref) => policy_ref.name == policy,
        None => snap
            .metadata
            .labels
            .as_ref()
            .and_then(|l| l.get(CONFIG_LABEL))
            .is_some_and(|label| *label == kopiur_api::naming::label_value(policy)),
    }
}

/// Does this Snapshot satisfy the label-backed half of a list query? **Pure.**
///
/// The client-side twin of [`label_selector`]: it answers the same question
/// about one already-fetched object that the selector answers server-side about
/// a collection. Both read the same two labels — [`CONFIG_LABEL`] for the policy
/// and [`ORIGIN_LABEL`] for the origin — so a caller that cannot push a selector
/// to the apiserver still selects exactly the rows one would have.
///
/// Deliberately NOT `status.origin`, even though it carries the same value: the
/// label is what the selector filters on, and the point of this function is that
/// the two paths agree. `label_selector_and_matches_filter_agree` pins it.
pub fn matches_filter(snap: &Snapshot, filter: &SnapshotListFilter) -> bool {
    let label = |key: &str| {
        snap.metadata
            .labels
            .as_ref()
            .and_then(|l| l.get(key))
            .map(String::as_str)
    };
    if let Some(policy) = &filter.policy
        && label(CONFIG_LABEL) != Some(kopiur_api::naming::label_value(policy).as_str())
    {
        return false;
    }
    if let Some(origin) = filter.origin
        && label(ORIGIN_LABEL) != Some(origin.label_value())
    {
        return false;
    }
    true
}

/// Does this Snapshot belong to the filtered repository? Two paths, matching
/// how the operator records the relationship:
/// - discovered Snapshots carry the repository UID as a dedup label;
/// - produced Snapshots pin the `RepositoryRef` in `status.resolved.repository`
///   (namespace absent = the Snapshot's own namespace).
pub fn matches_repository(snap: &Snapshot, filter: &RepoFilter) -> bool {
    if let Some(labels) = &snap.metadata.labels
        && labels.get(REPOSITORY_UID_LABEL) == Some(&filter.uid)
    {
        return true;
    }
    let Some(rref) = snap
        .status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .and_then(|r| r.repository.as_ref())
    else {
        return false;
    };
    filter.matches_ref(rref, snap.metadata.namespace.as_deref())
}

impl RepoFilter {
    /// Does `rref`, written on an object in `owner_ns`, point at this
    /// repository? **Pure.** Delegates to [`RepositoryRef::resolves_to`] — the
    /// one targeting rule the controller also uses — so an absent ref
    /// namespace means the owner's namespace, and a ClusterRepository matches
    /// on kind + name alone.
    pub fn matches_ref(&self, rref: &RepositoryRef, owner_ns: Option<&str>) -> bool {
        rref.resolves_to(
            owner_ns.unwrap_or_default(),
            self.kind,
            &self.name,
            self.namespace.as_deref(),
        )
    }
}

/// Convert a k8s-openapi `Time` (a `jiff::Timestamp` since k8s-openapi 0.27)
/// to the chrono type the humanizers use.
pub fn meta_time(
    t: &k8s_openapi::apimachinery::pkg::apis::meta::v1::Time,
) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp(t.0.as_second(), t.0.subsec_nanosecond().max(0) as u32)
}

/// Sort key: most recent first by run start time, falling back to CR creation
/// time for Snapshots that never started (Pending/Discovered).
pub fn sort_key(snap: &Snapshot) -> DateTime<Utc> {
    snap.status
        .as_ref()
        .and_then(|s| s.timing.as_ref())
        .and_then(|t| t.start_time.as_deref())
        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        .map(|t| t.with_timezone(&Utc))
        .or(snap
            .metadata
            .creation_timestamp
            .as_ref()
            .and_then(meta_time))
        .unwrap_or(DateTime::<Utc>::MIN_UTC)
}

/// The one "newest run first" order every snapshot list uses: [`sort_key`]
/// descending, then name, then namespace ascending — total and deterministic,
/// so two snapshots that started in the same second never swap places between
/// polls (the console) or depend on apiserver list order (the CLI under `-A`).
pub fn newest_first(a: &Snapshot, b: &Snapshot) -> std::cmp::Ordering {
    sort_key(b)
        .cmp(&sort_key(a))
        .then_with(|| a.metadata.name.cmp(&b.metadata.name))
        .then_with(|| a.metadata.namespace.cmp(&b.metadata.namespace))
}

/// Resolve a `--repository NAME` into a [`RepoFilter`] by looking the repo up
/// (its UID backs the discovered-Snapshot label path). Shared with `status`.
pub async fn resolve_repo_filter_for(
    ctx: &OpsCtx,
    name: &str,
    kind: RepositoryKind,
    repository_namespace: Option<&str>,
) -> Result<RepoFilter, OpsError> {
    match kind {
        RepositoryKind::Repository => {
            let ns = repository_namespace
                .map(str::to_string)
                .unwrap_or_else(|| ctx.namespace.clone());
            let api: Api<Repository> = Api::namespaced(ctx.client.clone(), &ns);
            let repo = get_repo(api, "Repository", "repositories", name, Some(&ns)).await?;
            Ok(RepoFilter {
                uid: repo.metadata.uid.unwrap_or_default(),
                name: name.to_string(),
                kind,
                namespace: Some(ns),
            })
        }
        RepositoryKind::ClusterRepository => {
            let api: Api<ClusterRepository> = Api::all(ctx.client.clone());
            let repo =
                get_repo(api, "ClusterRepository", "clusterrepositories", name, None).await?;
            Ok(RepoFilter {
                uid: repo.metadata.uid.unwrap_or_default(),
                name: name.to_string(),
                kind,
                namespace: None,
            })
        }
    }
}

async fn get_repo<K>(
    api: Api<K>,
    kind: &'static str,
    plural: &'static str,
    name: &str,
    namespace: Option<&str>,
) -> Result<K, OpsError>
where
    K: kube::Resource + Clone + std::fmt::Debug + serde::de::DeserializeOwned,
{
    api.get(name)
        .await
        .map_err(|e| classify_kube("get", kind, plural, namespace, Some(name), e))
}

/// List Snapshots in the context's scope, narrowed server-side by `selector`
/// (build one with [`label_selector`]), newest run first per [`newest_first`].
///
/// A repository filter is applied by the caller with [`matches_repository`]:
/// it is client-side by necessity, and filtering a stably-sorted list keeps
/// this ordering intact.
pub async fn list_snapshots(
    ctx: &OpsCtx,
    selector: Option<&str>,
) -> Result<Vec<Snapshot>, OpsError> {
    let api: Api<Snapshot> = ctx.scoped_api();
    let mut params = ListParams::default();
    if let Some(selector) = selector {
        params = params.labels(selector);
    }
    let list_ns = ctx.scope.namespace();
    let listed = api
        .list(&params)
        .await
        .map_err(|e| classify_kube("list", "Snapshot", "snapshots", list_ns, None, e))?;

    let mut snaps = listed.items;
    snaps.sort_by(newest_first);
    Ok(snaps)
}

#[cfg(test)]
mod label_value_tests;
#[cfg(test)]
mod tests;
