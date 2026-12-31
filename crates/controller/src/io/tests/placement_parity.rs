//! #893: a browse session and a backup of the same Snapshot must place the
//! repository's credential Secret the SAME way. They are decided in two
//! crates (`kopiur_ops::browse::resolve::session_creds` and the controller's
//! mover launch), which is how they drifted apart: browse refused a
//! hand-placed Secret a backup used. This table runs both over every
//! combination of the inputs and requires one answer.

use super::*;

use kopiur_api::ExecutionMode;
use kopiur_api::common::{RepositoryKind, SecretKeyRef};
use kopiur_api::creds::{CredsPlacement, creds_placement, mover_creds_secret_refs};
use kopiur_api::repository::RepositoryRoute;
use kopiur_ops::browse::resolve::{
    BrowseTarget, RepoHandle, SessionCreds, SessionProjection, central_session, session_creds,
};
use kopiur_ops::error::OpsError;

/// Where the Snapshot (and so an in-namespace mover or session) lives.
const SNAPSHOT_NS: &str = "media";
/// The operator namespace (a Central mover's and session's).
const OPERATOR_NS: &str = "kopiur-system";
const SESSION_JOB: &str = "browse-abc";

/// A placement with its borrowed payload dropped, so the two sides compare.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placed {
    InPlace,
    SelfManaged,
    Project,
    Deny,
    UnresolvedSource,
}

fn backend() -> Backend {
    Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    })
}

fn encryption(secret_ns: Option<&str>) -> Encryption {
    Encryption {
        password_secret_ref: SecretKeyRef {
            name: "creds".into(),
            namespace: secret_ns.map(str::to_string),
            key: None,
        },
    }
}

/// The repository's own namespace: a `Repository` lives beside the Snapshot,
/// a `ClusterRepository` has none.
fn repo_namespace(kind: RepositoryKind) -> Option<&'static str> {
    match kind {
        RepositoryKind::Repository => Some(SNAPSHOT_NS),
        RepositoryKind::ClusterRepository => None,
    }
}

/// The MOVER's placement, from the controller's own inputs: the job site
/// ([`RepoJobSite::of`]) gives the Job namespace and whether the consumer's
/// opt-in counts ([`RepoJobSite::projects_credentials`]); the owner gate is
/// what repository resolution reports (`credential_projection_allowed`: the
/// `ClusterRepository`'s `credentialProjection.allowed`, and always `false`
/// for a namespaced `Repository`).
fn mover_placement(
    kind: RepositoryKind,
    execution: ExecutionMode,
    opted_in: bool,
    allowed: bool,
    secret_ns: Option<&str>,
) -> Placed {
    let site = RepoJobSite::of(kind, execution, Some(OPERATOR_NS), false).expect("a job site");
    let job_ns = site.namespace(SNAPSHOT_NS);
    let owner_allowed = match kind {
        RepositoryKind::Repository => false,
        RepositoryKind::ClusterRepository => allowed,
    };
    let refs = mover_creds_secret_refs(&backend(), &encryption(secret_ns), repo_namespace(kind));
    assert_eq!(refs.len(), 1, "a filesystem repository has one credential");
    match creds_placement(
        refs[0].namespace.as_deref(),
        job_ns,
        site.projects_credentials(opted_in),
        owner_allowed,
    ) {
        CredsPlacement::InPlace => Placed::InPlace,
        CredsPlacement::SelfManaged => Placed::SelfManaged,
        CredsPlacement::Project { .. } => Placed::Project,
        CredsPlacement::Deny { .. } => Placed::Deny,
        CredsPlacement::UnresolvedSource => Placed::UnresolvedSource,
    }
}

/// The SESSION's placement, through `kopiur_ops::session_creds`.
fn session_placement(
    kind: RepositoryKind,
    execution: ExecutionMode,
    opted_in: bool,
    allowed: bool,
    secret_ns: Option<&str>,
) -> Placed {
    let repo = RepoHandle {
        kind,
        name: "nas".into(),
        uid: "uid-repo".into(),
        namespace: repo_namespace(kind).map(str::to_string),
        execution,
        route: RepositoryRoute::resolve(backend().split(), Some(&encryption(secret_ns)))
            .expect("direct storage"),
        backend: backend(),
        mode: Default::default(),
        mover_defaults: None,
    };
    let session_namespace = match central_session(&repo) {
        true => OPERATOR_NS,
        false => SNAPSHOT_NS,
    };
    let target = BrowseTarget {
        snapshot: "db-1".into(),
        namespace: SNAPSHOT_NS.into(),
        session_namespace: session_namespace.into(),
        kopia_snapshot_id: "k1".into(),
        repo,
        ca_bundle_pem: None,
        projection: SessionProjection { allowed, opted_in },
    };
    match session_creds(&target, SESSION_JOB) {
        Ok(creds) => {
            assert_eq!(creds.len(), 1, "{creds:?}");
            match &creds[0] {
                SessionCreds::Direct(_) => Placed::InPlace,
                SessionCreds::SelfManaged { .. } => Placed::SelfManaged,
                SessionCreds::Projected { .. } => Placed::Project,
            }
        }
        Err(OpsError::CredsOutsideSessionNamespace { .. }) => Placed::Deny,
        Err(OpsError::ClusterRepoSecretNamespaceMissing { .. }) => Placed::UnresolvedSource,
        Err(other) => panic!("an unexpected browse refusal: {other}"),
    }
}

#[test]
fn a_browse_session_places_credentials_exactly_as_the_backup_did() {
    let mut rows = 0;
    for kind in [
        RepositoryKind::Repository,
        RepositoryKind::ClusterRepository,
    ] {
        for execution in [ExecutionMode::InNamespace, ExecutionMode::Central] {
            for opted_in in [false, true] {
                for allowed in [false, true] {
                    for secret_ns in [None, Some(SNAPSHOT_NS), Some(OPERATOR_NS), Some("secrets")] {
                        let mover = mover_placement(kind, execution, opted_in, allowed, secret_ns);
                        let session =
                            session_placement(kind, execution, opted_in, allowed, secret_ns);
                        assert_eq!(
                            session, mover,
                            "{kind:?} execution={execution:?} opted_in={opted_in} \
                             allowed={allowed} secret_ns={secret_ns:?}"
                        );
                        rows += 1;
                    }
                }
            }
        }
    }
    assert_eq!(rows, 64);
}

/// The rows #893 was about, spelled out so the table above cannot pass by
/// both sides being wrong together.
#[test]
fn the_placements_that_matter_are_what_the_docs_say() {
    use ExecutionMode::{Central, InNamespace};
    use RepositoryKind::ClusterRepository;
    let secrets = Some("secrets");
    for (execution, opted_in, allowed, secret_ns, want, why) in [
        // #893: not opted in, Secret elsewhere: the hand-placed Secret is used.
        (
            InNamespace,
            false,
            false,
            secrets,
            Placed::SelfManaged,
            "self-managed",
        ),
        (
            InNamespace,
            false,
            true,
            secrets,
            Placed::SelfManaged,
            "allow alone copies nothing",
        ),
        (
            InNamespace,
            true,
            true,
            secrets,
            Placed::Project,
            "both gates open",
        ),
        (
            InNamespace,
            true,
            false,
            secrets,
            Placed::Deny,
            "owner gate closed",
        ),
        (
            InNamespace,
            true,
            true,
            None,
            Placed::UnresolvedSource,
            "nowhere to copy from",
        ),
        (
            InNamespace,
            true,
            true,
            Some(SNAPSHOT_NS),
            Placed::InPlace,
            "already there",
        ),
        // Central: nothing is ever copied, whatever the gates say.
        (
            Central,
            true,
            true,
            secrets,
            Placed::SelfManaged,
            "Central never projects",
        ),
        (
            Central,
            true,
            true,
            Some(OPERATOR_NS),
            Placed::InPlace,
            "where Central runs",
        ),
        (
            Central,
            true,
            true,
            Some(SNAPSHOT_NS),
            Placed::SelfManaged,
            "not where it runs",
        ),
    ] {
        assert_eq!(
            session_placement(ClusterRepository, execution, opted_in, allowed, secret_ns),
            want,
            "{why}"
        );
    }
}
