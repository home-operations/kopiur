//! The #168 verification escape hatch: verification unlocks once a repository
//! holds a successful OR discovered/replicated snapshot. Pure gate + scope
//! decisions, the identity keys the probe matches on, and the thin labeled-LIST
//! IO behind them.

use crate::consts::{ORIGIN_LABEL, REPOSITORY_UID_LABEL};
use crate::context::Context;
use crate::error::Result;
use crate::io::ResolvedRepository;
use kopiur_api::identity::RecordedLookup;
use kopiur_api::{Origin, Snapshot};
use kube::Api;
use kube::api::ListParams;
use std::collections::BTreeSet;

/// Whether verification is *unlocked*: a snapshot actually exists to verify. Pure.
///
/// The `tier_after` catch-up (a "never verified" policy anchors a year ago so the
/// first slot is immediately past-due) is deliberate for missed slots — but on a
/// brand-new policy it would fire a verify Job *before any backup exists*, and the
/// mover fails hard (`deep verify found no snapshot to restore …`, #168). Gate it:
/// schedule no verify until either this policy has produced a successful backup
/// covering THIS member's path (`snapshot_policy::member_has_success`)
/// OR its resolved repository already contains a **discovered** (adopted) or
/// **replicated** row AT THIS MEMBER'S IDENTITY
/// (`discovered_identities`) — the adopted-repo escape hatch, where deep
/// verify legitimately resolves the latest repo snapshot for the identity.
///
/// Both inputs are per (repository x member). An earlier shape ORed in "this
/// repository holds SOME discovered/replicated row", which is the ordinary state
/// of a new policy on a shared repository (see
/// `AdoptionSummary::last_scan_unmatched`): it unlocked verification for an
/// identity with no manifest at all, and since a quick verify that covered
/// nothing is now terminal, that meant a FAILED verify Job every slot until the
/// policy's first own backup landed.
pub fn verification_unlocked(has_successful: bool, has_discovered: bool) -> bool {
    has_successful || has_discovered
}

/// Where to look for a repository's **discovered** (adopted) `Snapshot` CRs when
/// probing the #168 escape hatch. Derived purely from whether the policy's resolved
/// repository is namespaced or cluster-scoped — the two placements the catalog uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveredProbeScope {
    /// Namespaced [`Repository`](kopiur_api::Repository): the catalog materializes
    /// discovered rows in a single namespace ([`crate::catalog::Placement::Namespace`]),
    /// so a namespaced LIST there suffices.
    Namespace(String),
    /// Cluster-scoped [`ClusterRepository`](kopiur_api::ClusterRepository): the catalog
    /// scatters discovered rows across identity-hostname namespaces / the
    /// `fallbackNamespace` ([`crate::catalog::Placement::Cluster`]) — generally NOT the
    /// policy's namespace — so probe cluster-wide. The `repository-uid` label already
    /// scopes the LIST to this repository's rows, so the wide scan can't false-positive
    /// on another repo's discovered snapshots.
    ClusterWide,
}

/// **Pure.** Decide where [`discovered_identities`] should LIST, from the
/// resolved repository's own namespace ([`ResolvedRepository::repo_namespace`]).
///
/// Namespaced repos probe **their own** namespace, not the probing policy's: the
/// catalog materializes discovered rows in the repository's namespace
/// ([`crate::catalog::Placement::Namespace`]), and `RepositoryRef` allows a policy to
/// reference a `Repository` in a different namespace from its own
/// (`kopiur_api::validate::repository`) — so a same-namespace assumption silently
/// never unlocks verification for a cross-namespace-referenced adopted repository. A
/// `ClusterRepository` (`repo_namespace: None`) scatters its rows across arbitrary,
/// per-identity namespaces the reconciler can't enumerate a priori, so the only
/// correct probe there is cluster-wide — otherwise an *adopted* `ClusterRepository`
/// would never unlock verification before its first child backup (#168 regression).
pub fn discovered_probe_scope(repo_namespace: Option<&str>) -> DiscoveredProbeScope {
    match repo_namespace {
        Some(ns) => DiscoveredProbeScope::Namespace(ns.to_string()),
        None => DiscoveredProbeScope::ClusterWide,
    }
}

/// How many `Snapshot` rows one page of the #168 discovered-identity probe
/// reads. Only the identity triples are retained, so this bounds the request
/// size, not the result.
const DISCOVERED_PROBE_PAGE_SIZE: u32 = 500;

/// A kopia identity reduced to its comparable triple —
/// `(username, hostname, sourcePath)` — for the #168 discovered-row probe.
///
/// Same equality rule as adoption's own structural match: all three components
/// must be equal, and `None` is deliberately DISTINCT from `Some("")` (a
/// pathless identity is a different kopia address from one with an empty path).
pub type IdentityKey = (String, String, Option<String>);

/// **Pure.** The key of a row's recorded identity (`status.snapshot.identity`).
/// See [`IdentityKey`].
pub fn identity_key(id: &kopiur_api::common::ResolvedIdentity) -> IdentityKey {
    (
        id.username.clone(),
        id.hostname.clone(),
        id.source_path.clone(),
    )
}

/// **Pure.** The [`identity_key`] a member's snapshots carry.
pub fn lookup_key(lookup: &RecordedLookup) -> IdentityKey {
    (
        lookup.username().to_string(),
        lookup.hostname().to_string(),
        lookup.path().map(str::to_string),
    )
}

/// **Pure.** Which identities the #168 catalog probe is worth asking about:
/// the still-GATED members' only, given `(has_successful, identity key)` per
/// member.
///
/// An EMPTY result means skip the read entirely — once every member has a
/// Succeeded child covering its own path, no adopted row can change any
/// outcome, so the paged LIST is not worth a request. Handing the wanted set to
/// [`discovered_identities`] also lets it drop every irrelevant row and stop as
/// soon as all of them are found, which collapses the common case to one page.
pub fn probe_identities(cells: &[(bool, IdentityKey)]) -> BTreeSet<IdentityKey> {
    cells
        .iter()
        .filter(|(has_successful, _)| !has_successful)
        .map(|(_, key)| key.clone())
        .collect()
}

/// Whether the policy's resolved repository already carries **discovered**
/// (adopted) or **replicated** snapshots — the #168 verification escape hatch.
/// A cheap labeled LIST scoped by the repo-uid label plus a SET-BASED origin
/// selector (`origin in (discovered, replicated)`): discovered rows are what
/// the catalog scanner stamps on every materialized foreign snapshot
/// (`crate::catalog`), and replicated rows are the dest-side copy CRs a
/// `SnapshotReplication` mints — a destination repository holding ONLY copies
/// has verifiable content and must not look empty to this gate. `true` as soon
/// as one of either exists. The [`DiscoveredProbeScope`] (from
/// [`discovered_probe_scope`]) selects namespaced vs cluster-wide so an
/// adopted `ClusterRepository`'s scattered rows are seen. Thin IO over the
/// pure [`verification_unlocked`] gate.
async fn discovered_identities(
    client: &kube::Client,
    scope: &DiscoveredProbeScope,
    repo_uid: &str,
    wanted: &BTreeSet<IdentityKey>,
) -> Result<BTreeSet<IdentityKey>> {
    let api: Api<Snapshot> = match scope {
        DiscoveredProbeScope::Namespace(ns) => Api::namespaced(client.clone(), ns),
        DiscoveredProbeScope::ClusterWide => Api::all(client.clone()),
    };
    let selector = format!(
        "{REPOSITORY_UID_LABEL}={repo_uid},{ORIGIN_LABEL} in ({},{})",
        Origin::Discovered.label_value(),
        Origin::Replicated.label_value()
    );
    let mut found: BTreeSet<IdentityKey> = BTreeSet::new();
    let mut token: Option<String> = None;
    loop {
        let mut lp = ListParams::default()
            .labels(&selector)
            .limit(DISCOVERED_PROBE_PAGE_SIZE);
        if let Some(t) = &token {
            lp = lp.continue_token(t);
        }
        let page = api.list(&lp).await?;
        token = page.metadata.continue_.clone().filter(|t| !t.is_empty());
        // Only the WANTED identity triples are kept, never the objects, so a
        // shared repository with a large foreign catalog costs memory bounded
        // by the gated member count rather than by the catalog. Paginated
        // rather than `.limit()`ed because COMPLETENESS is load-bearing: a
        // truncated read is indistinguishable from "this identity has no
        // adopted snapshot" and would leave an adopted repository's
        // verification silently gated forever.
        found.extend(
            page.items
                .iter()
                .filter_map(|s| s.status.as_ref()?.snapshot.as_ref())
                .map(|info| identity_key(&info.identity))
                .filter(|k| wanted.contains(k)),
        );
        // Every gated member is accounted for: no later page can change an
        // answer, so stop. This does NOT weaken completeness — it only skips
        // reading rows whose identities we already have.
        if found.len() == wanted.len() || token.is_none() {
            return Ok(found);
        }
    }
}

/// Thin IO: the #168 escape-hatch index for ONE repository — hoisted out of
/// [`verify_step`](super::verify_step) by the caller so a fanned-out policy runs it once per
/// repository instead of once per (repository x member) cell.
///
/// `wanted` is [`probe_identities`]' output: which of this repository's
/// identities are still gated and therefore worth asking about. An empty set
/// skips the read entirely, with no request at all.
///
/// Probed in the repository's OWN namespace (not the policy's — `RepositoryRef`
/// allows a cross-namespace reference), or cluster-wide for a cluster-scoped
/// repository (`repo_namespace == None`), which scatters its discovered rows
/// across per-identity namespaces.
pub async fn discovered_identity_index(
    ctx: &Context,
    repo: &ResolvedRepository,
    wanted: &BTreeSet<IdentityKey>,
) -> Result<BTreeSet<IdentityKey>> {
    if wanted.is_empty() {
        return Ok(BTreeSet::new());
    }
    let scope = discovered_probe_scope(repo.repo_namespace.as_deref());
    discovered_identities(&ctx.client, &scope, &repo.owner_ref.uid, wanted).await
}
