//! Mapping request strings onto closed enums and namespaced targets: kinds,
//! namespaces, repository references and maintenance targets.

use kopiur_api::ManualRunMode;
use kopiur_api::common::{RepositoryKind, RepositoryRef};
use kopiur_ops::maintenance::MaintenanceTarget;
use kopiur_ops::replication::ReplicationKind;
use kopiur_ops::suspend::SuspendableKind;

use kopiur_ui_model::requests::{MaintenanceRunBody, RepositoryRefBody};

use crate::api::RepositoryKindPath;
use crate::api::problem::ApiError;

use super::extract::invalid_body;

/// Accepted spellings for one suspendable kind: the kebab-case token the SPA
/// sends, and the lowercased CRD kind a hand-written request is likely to use.
pub(super) const SUSPENDABLE_KINDS: &[(&str, &str, SuspendableKind)] = &[
    ("policy", "snapshotpolicy", SuspendableKind::Policy),
    ("schedule", "snapshotschedule", SuspendableKind::Schedule),
    ("repository", "repository", SuspendableKind::Repository),
    (
        "cluster-repository",
        "clusterrepository",
        SuspendableKind::ClusterRepository,
    ),
    (
        "replication",
        "repositoryreplication",
        SuspendableKind::Replication,
    ),
    (
        "snapshot-replication",
        "snapshotreplication",
        SuspendableKind::SnapshotReplication,
    ),
];

/// Parse `SuspendBody::kind`.
///
/// Case-insensitive over both spellings in [`SUSPENDABLE_KINDS`], because the
/// field's own contract calls it "the CRD kind" while the SPA sends the
/// kebab-case token; accepting one and rejecting the other would fail a correct
/// request over a cosmetic difference. Anything else is a 400 listing every
/// accepted token — never a default, because suspending the wrong kind of object
/// stops backups the caller did not ask to stop.
pub(super) fn suspendable_kind(raw: &str) -> Result<SuspendableKind, ApiError> {
    let want = raw.trim().to_ascii_lowercase();
    SUSPENDABLE_KINDS
        .iter()
        .find(|(token, crd, _)| *token == want || *crd == want)
        .map(|(_, _, kind)| *kind)
        .ok_or_else(|| {
            invalid_body(format!(
                "{raw:?} is not a suspendable kind; expected one of {}",
                SUSPENDABLE_KINDS
                    .iter()
                    .map(|(token, _, _)| *token)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })
}

/// Parse a repository kind — `ScanCatalogBody::kind` and
/// `RepositoryRefBody::kind`.
///
/// [`RepositoryKindPath::parse`], the same parser the two `{kind}` path routes
/// read their segment with. It used to hand-match the three spellings here, and
/// they happened to agree — which is exactly how the drift between the read
/// route and the browse route began, and its refusal already listed only two of
/// the three it accepted. One table, one parser, one error text.
pub(super) fn repository_kind(raw: &str) -> Result<RepositoryKind, ApiError> {
    RepositoryKindPath::parse(raw)
        .map(RepositoryKindPath::kind)
        .ok_or_else(|| {
            invalid_body(format!(
                "{raw:?} is not a repository kind; expected one of {}",
                RepositoryKindPath::accepted_spellings()
            ))
        })
}

/// Parse `MaintenanceRunBody::mode` with the operator's own annotation parser, so
/// the UI cannot accept a mode the reconciler would not honor.
pub(super) fn manual_run_mode(raw: &str) -> Result<ManualRunMode, ApiError> {
    ManualRunMode::parse(raw.trim()).ok_or_else(|| {
        invalid_body(format!(
            "{raw:?} is not a maintenance run mode; expected quick or full"
        ))
    })
}

/// The namespace a namespaced action runs in, refusing an empty one.
///
/// Every namespace input in this module goes through here, including the four
/// that are a required `String` on the wire. Required is not the same as
/// non-empty: a Helm chart renders a nulled value as `""`, and a hand-written
/// request can send it outright. `Api::namespaced(client, "")` does not fail —
/// it builds `.../namespaces//<plural>`, a URL naming a *different* collection —
/// so an empty namespace has to be a 400 rather than a request against whatever
/// that resolves to.
pub(super) fn require_namespace<'a>(
    kind_label: &str,
    namespace: &'a str,
) -> Result<&'a str, ApiError> {
    if namespace.is_empty() {
        return Err(invalid_body(format!(
            "namespace is required for {kind_label}, which is a namespaced kind"
        )));
    }
    Ok(namespace)
}

/// [`require_namespace`] for the two bodies whose namespace is optional because
/// the kind may be cluster-scoped.
///
/// A cluster-scoped kind needs none, and one sent anyway is meaningless rather
/// than malformed — the CRD has no namespace for it to disagree with — so it is
/// dropped instead of refused.
pub(super) fn action_namespace(
    namespaced: bool,
    kind_label: &str,
    namespace: Option<&str>,
) -> Result<Option<String>, ApiError> {
    if !namespaced {
        return Ok(None);
    }
    require_namespace(kind_label, namespace.unwrap_or_default()).map(|ns| Some(ns.to_string()))
}

/// Which [`MaintenanceTarget`] a run request names.
///
/// Exactly one of `name` and `repository`: naming both is ambiguous (they can
/// disagree, and firing at a guess would run maintenance on the wrong
/// repository), naming neither says nothing at all. Both are 400s rather than a
/// precedence rule, so the caller learns which field to drop.
pub(super) fn maintenance_target(body: &MaintenanceRunBody) -> Result<MaintenanceTarget, ApiError> {
    match (body.name.as_deref(), body.repository.as_ref()) {
        (Some(name), None) => Ok(MaintenanceTarget::Named(name.to_string())),
        (None, Some(repo)) => Ok(MaintenanceTarget::ByRepository {
            kind: repository_kind(&repo.kind)?,
            name: repo.name.clone(),
        }),
        (Some(_), Some(_)) => Err(invalid_body(
            "name and repository both name a maintenance target; send exactly one",
        )),
        (None, None) => Err(invalid_body(
            "neither name nor repository was given; send exactly one to say which Maintenance \
             to run",
        )),
    }
}

/// Map a wire repository reference onto the CRD's own.
pub(super) fn repository_ref(body: &RepositoryRefBody) -> Result<RepositoryRef, ApiError> {
    let kind = repository_kind(&body.kind)?;
    Ok(RepositoryRef {
        kind,
        name: body.name.clone(),
        // Meaningless for a ClusterRepository (and forbidden on the CRD), so it
        // is dropped here rather than sent for the apiserver to reject.
        namespace: match kind {
            RepositoryKind::Repository => body.namespace.clone(),
            RepositoryKind::ClusterRepository => None,
        },
    })
}

// --- restore mapping --------------------------------------------------------

/// Accepted spellings for one replication kind: the kebab-case token and the
/// lowercased CRD kind, exactly as [`SUSPENDABLE_KINDS`] does it.
pub(super) const REPLICATION_KINDS: &[(&str, &str, ReplicationKind)] = &[
    (
        "replication",
        "repositoryreplication",
        ReplicationKind::RepositoryReplication,
    ),
    (
        "snapshot-replication",
        "snapshotreplication",
        ReplicationKind::SnapshotReplication,
    ),
];

/// Parse `ReplicationRunBody::kind`.
///
/// Same two-spelling, case-insensitive rule as [`suspendable_kind`] — a caller
/// who writes `RepositoryReplication` for one endpoint and `replication` for the
/// other should not have to remember which endpoint wanted which. Unknown input
/// is a 400 listing the accepted tokens rather than a silent fall back to
/// detection, because detection can pick the kind the caller was trying to rule
/// out.
pub(super) fn replication_kind(raw: &str) -> Result<ReplicationKind, ApiError> {
    let want = raw.trim().to_ascii_lowercase();
    REPLICATION_KINDS
        .iter()
        .find(|(token, crd, _)| *token == want || *crd == want)
        .map(|(_, _, kind)| *kind)
        .ok_or_else(|| {
            invalid_body(format!(
                "{raw:?} is not a replication kind; expected one of {}, or omit kind to \
                 detect it from the name",
                REPLICATION_KINDS
                    .iter()
                    .flat_map(|(token, _, kind)| [*token, replication_kind_label(*kind)])
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })
}

/// The CRD kind name for a replication kind. Exhaustive over [`ReplicationKind`],
/// so a third replication kind cannot compile until the receipt names it.
pub(super) fn replication_kind_label(kind: ReplicationKind) -> &'static str {
    match kind {
        ReplicationKind::RepositoryReplication => "RepositoryReplication",
        ReplicationKind::SnapshotReplication => "SnapshotReplication",
    }
}
