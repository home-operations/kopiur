//! Pure session-Job shaping: names, labels, pod metadata, the mover work
//! spec, and the credential projection's metadata and ownerRef.

use std::collections::BTreeMap;
use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;

use kopiur_api::common::{MoverDefaults, RepositoryKind};
use kopiur_api::consts::{
    SESSION_BROWSE, SESSION_CREDS_LABEL, SESSION_CREDS_PROJECTED, SESSION_LABEL,
    SESSION_REPO_LABEL, SESSION_SNAPSHOT_ANNOTATION,
};
use kopiur_api::naming::fnv1a;
use kopiur_mover::jobs::{self};
use kopiur_mover::repo_meta::{ConnectError, backend_to_repository_connect};
use kopiur_mover::workspec::{
    BrowseSessionOp, MoverWorkSpec, Operation, ResolvedIdentity, TargetRef,
};

use crate::browse::resolve::{BrowseTarget, RepoHandle, SessionCreds};

/// Deterministic session Job name for a repository:
/// `kopiur-browse-<name≤24>-<hash8 of kind/ns/name>`. Deterministic so a second
/// invocation finds (and reuses) the warm session; hashed so two repositories
/// whose truncated names collide still get distinct Jobs. Always well under the
/// 63-char limit pod names derive from.
pub fn session_job_name(kind: RepositoryKind, namespace: Option<&str>, name: &str) -> String {
    let key = format!(
        "{}/{}/{name}",
        kind.kind_str(),
        namespace.unwrap_or_default()
    );
    let hash8 = format!("{:016x}", fnv1a(key.as_bytes()));
    let short: String = name.chars().take(24).collect();
    format!("kopiur-browse-{short}-{}", &hash8[..8])
}

/// The labels stamped on a session Job: `session=browse` +
/// `session-repo=<Kind>-<name>` (bounded, see [`session_repo_label_value`]).
/// They describe the Job to a human and to the operator's watch; a session is
/// FOUND by its name ([`session_job_name`]), not by selecting on these.
pub fn session_labels(kind: RepositoryKind, name: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (SESSION_LABEL.to_string(), SESSION_BROWSE.to_string()),
        (
            SESSION_REPO_LABEL.to_string(),
            session_repo_label_value(kind, name),
        ),
    ])
}

/// Which of a repository's `moverDefaults` pod-metadata fields a browse SESSION
/// pod takes, as `(pod_labels, pod_annotations)`.
///
/// **ASYMMETRIC ON PURPOSE: annotations yes, labels no.**
///
/// `podAnnotations` are applied because the canonical use is a mesh sidecar
/// opt-out (`sidecar.istio.io/inject: "false"`), and that matters MORE for a
/// session than for a batch mover: an injected sidecar that never exits would
/// outlive the session's TTL and leave a pod running after the user's command
/// returned.
///
/// `podLabels` are NOT applied, because the canonical `podLabels` value is a
/// Kueue `kueue.x-k8s.io/queue-name` — which would park a human's interactive
/// `kubectl kopiur browse` behind the nightly backup queue. That is the same
/// hazard `kopiur_controller::pool` avoids by excluding `BrowseSession` from
/// the repository concurrency pool: a person waiting at a terminal is not batch
/// work, and the field alone cannot tell admission which it is.
///
/// A pure fn (not an inline expression at the Job-build site) so the asymmetry
/// is assertable without a cluster.
pub fn session_pod_metadata(defaults: Option<&MoverDefaults>) -> SessionPodMetadata {
    SessionPodMetadata {
        pod_labels: None,
        pod_annotations: defaults.and_then(|d| d.pod_annotations.clone()),
    }
}

/// What [`session_pod_metadata`] decides a session pod carries. `pod_labels` is
/// a field rather than an omission so the deliberate `None` is visible at the
/// Job-build site and cannot be "fixed" by someone who assumes it was forgotten.
#[derive(Debug, PartialEq, Eq)]
pub struct SessionPodMetadata {
    /// Always `None` — see [`session_pod_metadata`].
    pub pod_labels: Option<BTreeMap<String, String>>,
    /// `moverDefaults.podAnnotations`, passed through.
    pub pod_annotations: Option<BTreeMap<String, String>>,
}

/// The `session-repo` label value: `<Kind>-<name>`, bounded by the shared
/// [`kopiur_api::naming::label_value`] (#887). Byte-identical for every value
/// that fits 63 characters; a longer one keeps its head and gets a hash of the
/// whole value, so it is always a VALID label value (a bare 63-byte cut could
/// end in `-` or `.`, which the apiserver rejects with a 422, and could split
/// a multi-byte character) and two long repository names stay distinct.
///
/// A value over 63 characters therefore differs from what a client before
/// #887 stamped (the bare cut). Nothing may select on this value to find a
/// session: Jobs created by that client are still running under the old one.
pub fn session_repo_label_value(kind: RepositoryKind, name: &str) -> String {
    kopiur_api::naming::label_value(&format!("{}-{name}", kind.kind_str()))
}

/// Whether a session Job is already finished/failed/being-deleted (so a new
/// one must replace it rather than be "reused"). Pure.
pub fn job_is_terminal(job: &Job) -> bool {
    if job.metadata.deletion_timestamp.is_some() {
        return true;
    }
    job.status
        .as_ref()
        .and_then(|s| s.conditions.as_ref())
        .is_some_and(|conds| {
            conds
                .iter()
                .any(|c| (c.type_ == "Complete" || c.type_ == "Failed") && c.status == "True")
        })
}

/// Build the session's mover work spec. Browse ignores the identity/targetRef
/// operationally, but they are filled honestly: the identity names the client as
/// the actor, the targetRef names the repository the session holds open. Pure.
pub fn session_work_spec(
    target: &BrowseTarget,
    ttl: Duration,
) -> Result<MoverWorkSpec, ConnectError> {
    Ok(MoverWorkSpec {
        version: 1,
        operation: Operation::BrowseSession(BrowseSessionOp {
            ttl_seconds: ttl.as_secs(),
        }),
        identity: ResolvedIdentity {
            username: "kubectl-kopiur-browse".into(),
            hostname: target.namespace.clone(),
            source_path: String::new(),
        },
        repository: backend_to_repository_connect(
            &target.repo.backend,
            target.repo.mode,
            target.ca_bundle_pem.clone(),
        )?,
        target_ref: TargetRef {
            api_version: kopiur_api::consts::API_VERSION.into(),
            kind: target.repo.kind.kind_str().into(),
            name: target.repo.name.clone(),
            namespace: target.namespace.clone(),
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: Default::default(),
        cache: Default::default(),
        throttle: Default::default(),
    })
}

/// What a session Job whose credentials the operator copies carries, so the
/// operator finds it and can check it: the `session-creds=projected` label it
/// watches, and the `Snapshot` it was started for, whose pinned opt-in the
/// operator re-reads before copying anything.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SessionProjectionMetadata {
    /// Labels added to the Job.
    pub labels: BTreeMap<String, String>,
    /// Annotations added to the Job.
    pub annotations: BTreeMap<String, String>,
}

/// [`SessionProjectionMetadata`] for a session loading `creds`: empty unless one
/// of them is a copy. Pure.
pub fn session_projection_metadata(
    creds: &[SessionCreds],
    snapshot: &str,
) -> SessionProjectionMetadata {
    if !creds
        .iter()
        .any(|c| matches!(c, SessionCreds::Projected { .. }))
    {
        return SessionProjectionMetadata::default();
    }
    SessionProjectionMetadata {
        labels: BTreeMap::from([(
            SESSION_CREDS_LABEL.to_string(),
            SESSION_CREDS_PROJECTED.to_string(),
        )]),
        annotations: BTreeMap::from([(
            SESSION_SNAPSHOT_ANNOTATION.to_string(),
            snapshot.to_string(),
        )]),
    }
}

/// The session Job's ownerReference: the Repository/ClusterRepository it holds
/// open, so deleting the repository reaps any session.
pub(super) fn owner_ref_for_repo(repo: &RepoHandle) -> OwnerReference {
    jobs::owner_ref(repo.kind.kind_str(), &repo.name, &repo.uid)
}
