//! Where a mover Job runs: a backup's pinned [`MoverSite`], a repository-only
//! Job's [`RepoJobSite`], and the operator namespace central execution uses.

use super::*;

use kopiur_api::ExecutionMode;
use kopiur_api::snapshot::JobStatus;

use crate::io::staging::staged_child_name;

/// See [`MoverSite::with_bind_hint`].
const CENTRAL_BIND_HINT: &str = "Under `execution.mode: Central` a staged PVC that never binds \
     usually means the CSI driver's external-provisioner runs without \
     `--feature-gates=CrossNamespaceVolumeDataSource=true`, or lacks `get`/`list`/`watch` on \
     `referencegrants.gateway.networking.k8s.io` (see the PVC's events)";

/// Where a backup's mover Job, its pods, and its staged PVC live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoverSite {
    /// The `Snapshot`'s own namespace; the Job is named after the `Snapshot` and
    /// owner-referenced to it.
    InNamespace,
    /// The operator namespace (`execution.mode: Central`).
    Central(CentralSite),
}

/// The operator-namespace location of a centrally executed backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CentralSite {
    /// The namespace the Job and staged PVC live in.
    pub namespace: String,
    /// The mover Job's name ([`central_job_name`]).
    pub job_name: String,
}

impl MoverSite {
    /// The site a run already committed to, read from `status.job`. A run with no
    /// pinned namespace is in-namespace: the pin is written before any central
    /// object is created, so its absence proves none exists.
    pub fn pinned(job: Option<&JobStatus>, snapshot_ns: &str, snapshot_name: &str) -> MoverSite {
        match job.and_then(|j| j.namespace.as_ref()) {
            Some(namespace) => MoverSite::Central(CentralSite {
                namespace: namespace.clone(),
                job_name: job
                    .and_then(|j| j.name.clone())
                    .unwrap_or_else(|| central_job_name(snapshot_ns, snapshot_name)),
            }),
            None => MoverSite::InNamespace,
        }
    }

    /// Whether a mover at this site may be handed a PROJECTED copy of a
    /// credential Secret, given the consumer's `credentialProjection.enabled`.
    /// Never at a central site: the copy must be owned by a CR in the Job's
    /// namespace, and the operator namespace holds none. Browse sessions
    /// follow the same rule (`kopiur_ops::browse::resolve::session_creds`);
    /// `io::tests::placement_parity` pins the two together.
    pub fn projects_credentials(&self, opted_in: bool) -> bool {
        match self {
            MoverSite::InNamespace => opted_in,
            MoverSite::Central(_) => false,
        }
    }

    /// The namespace of the mover Job, its pods, and the staged PVC.
    pub fn namespace<'a>(&'a self, snapshot_ns: &'a str) -> &'a str {
        match self {
            MoverSite::InNamespace => snapshot_ns,
            MoverSite::Central(site) => &site.namespace,
        }
    }

    /// The mover Job's name.
    pub fn job_name(&self, snapshot_name: &str) -> String {
        match self {
            MoverSite::InNamespace => crate::naming::capped_job_name(snapshot_name),
            MoverSite::Central(site) => site.job_name.clone(),
        }
    }

    /// The staged PVC's name.
    pub fn staged_pvc_name(&self, snapshot_name: &str) -> String {
        match self {
            MoverSite::InNamespace => crate::io::staging::staged_pvc_name(snapshot_name),
            MoverSite::Central(site) => staged_child_name(&site.job_name, "src"),
        }
    }

    /// A staged-PVC bind failure `message`, with what usually causes it under
    /// central execution appended: the provisioner side of the cross-namespace
    /// feature, which the operator cannot observe directly. Unchanged in-namespace.
    pub fn with_bind_hint(&self, message: String) -> String {
        match self {
            MoverSite::InNamespace => message,
            MoverSite::Central(_) => format!("{message}. {CENTRAL_BIND_HINT}"),
        }
    }

    /// Whether an object found under one of this run's names belongs to some
    /// OTHER run, so this run must neither use nor delete it.
    ///
    /// Central and in-namespace runs share the operator namespace, and a central
    /// object's name is a legal `Snapshot` name. So the check runs both ways: a
    /// central run owns only objects labelled with its UID, and an in-namespace
    /// run owns no object that carries the central label at all.
    pub fn is_foreign(&self, meta: &kube::core::ObjectMeta, uid: &str) -> bool {
        match self {
            MoverSite::InNamespace => has_central_mark(meta),
            MoverSite::Central(_) => !is_ours(meta, uid),
        }
    }

    /// Whether this run may have staged objects to reap. In-namespace that is
    /// what `status.staged` records (`staged_recorded`). A central run counts from
    /// its pin on: its staged PVC is created before `status.staged` is stamped
    /// and has no owner reference, so nothing else would ever reap it.
    pub fn may_have_stage(&self, staged_recorded: bool) -> bool {
        match self {
            MoverSite::InNamespace => staged_recorded,
            MoverSite::Central(_) => true,
        }
    }

    /// The `status.job` pin recording this site, `None` in-namespace (where the
    /// status stays byte-identical to a build without central execution).
    pub fn status_pin(&self) -> Option<serde_json::Value> {
        match self {
            MoverSite::InNamespace => None,
            MoverSite::Central(site) => Some(serde_json::json!({
                "name": site.job_name,
                "namespace": site.namespace,
            })),
        }
    }
}

/// The central mover Job's name for the `Snapshot` `snapshot_ns/snapshot_name`:
/// a legible prefix of the `Snapshot` name plus the full 64-bit FNV-1a of
/// `<namespace>/<name>`. The hash is ALWAYS present: two namespaces may each
/// hold a `Snapshot` of the same name, and both Jobs land in one namespace.
/// Bounded by [`kopiur_api::consts::JOB_NAME_MAX`].
pub fn central_job_name(snapshot_ns: &str, snapshot_name: &str) -> String {
    let hash = crate::naming::wide_hash(&format!("{snapshot_ns}/{snapshot_name}"));
    let keep = kopiur_api::consts::JOB_NAME_MAX - (hash.len() + 1);
    let prefix: String = snapshot_name.chars().take(keep).collect();
    format!("{}-{hash}", prefix.trim_end_matches(['-', '.']))
}

/// Why central execution cannot run at all on this install, if it cannot.
/// `operator_namespace` is `KOPIUR_NAMESPACE`; `namespaced_install` is a
/// Role-scoped install, whose RBAC reaches one namespace only.
pub fn central_site_for(
    operator_namespace: Option<&str>,
    namespaced_install: bool,
    snapshot_ns: &str,
    snapshot_name: &str,
) -> std::result::Result<CentralSite, (&'static str, String)> {
    let namespace = central_namespace(operator_namespace, namespaced_install).map_err(
        |(reason, message)| {
            (
                reason,
                format!("{message}. The next scheduled run (or a new Snapshot) retries"),
            )
        },
    )?;
    Ok(CentralSite {
        namespace,
        job_name: central_job_name(snapshot_ns, snapshot_name),
    })
}

/// The namespace central movers run in, or why this install has none. The
/// message is a full sentence without its final period, so a caller can append
/// what happens next.
pub fn central_namespace(
    operator_namespace: Option<&str>,
    namespaced_install: bool,
) -> std::result::Result<String, (&'static str, String)> {
    if namespaced_install {
        return Err((
            REASON_CENTRAL_UNAVAILABLE,
            "the repository sets `execution.mode: Central`, but this is a namespaced install \
             (`installScope: namespaced`), whose Role cannot create objects in a second \
             namespace. Fix: use a cluster-scoped install, or remove `execution` from the \
             ClusterRepository"
                .to_string(),
        ));
    }
    match operator_namespace.filter(|ns| !ns.is_empty()) {
        Some(namespace) => Ok(namespace.to_string()),
        None => Err((
            REASON_CENTRAL_UNAVAILABLE,
            "the repository sets `execution.mode: Central`, but the operator does not know its own \
             namespace. Fix: set the `KOPIUR_NAMESPACE` environment variable on the controller \
             (the Helm chart sets it), or remove `execution` from the ClusterRepository"
                .to_string(),
        )),
    }
}

/// Where a mover Job that reads only the repository runs: a verification or a
/// pin. Such a Job mounts no workload volume, so under `execution.mode:
/// Central` it needs nothing from the workload namespace, and the repository
/// credentials stay out of it.
///
/// Unlike a backup, the site is not pinned in status. These Jobs hold no data:
/// if the repository's `execution` changes while one runs, the Job left at the
/// old site finishes or expires by its TTL, and the next reconcile starts the
/// work again at the new site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoJobSite {
    /// In the owning CR's namespace, with an owner reference to it.
    InNamespace,
    /// In the operator namespace, marked with the owner's UID.
    Central {
        /// The operator namespace.
        namespace: String,
    },
}

impl RepoJobSite {
    /// The site the repository asks for. Only a `ClusterRepository` can ask for
    /// `Central` (a namespaced `Repository` has no `execution` field).
    pub fn of(
        kind: kopiur_api::common::RepositoryKind,
        mode: ExecutionMode,
        operator_namespace: Option<&str>,
        namespaced_install: bool,
    ) -> std::result::Result<Self, (&'static str, String)> {
        use kopiur_api::common::RepositoryKind;
        match (kind, mode) {
            (RepositoryKind::ClusterRepository, ExecutionMode::Central) => {
                central_namespace(operator_namespace, namespaced_install)
                    .map(|namespace| RepoJobSite::Central { namespace })
            }
            (RepositoryKind::ClusterRepository, ExecutionMode::InNamespace)
            | (RepositoryKind::Repository, _) => Ok(RepoJobSite::InNamespace),
        }
    }

    /// Whether a mover at this site may be handed a PROJECTED copy of a
    /// credential Secret, given the consumer's `credentialProjection.enabled`.
    /// Never at a central site: the copy must be owned by a CR in the Job's
    /// namespace, and the operator namespace holds none. Browse sessions
    /// follow the same rule (`kopiur_ops::browse::resolve::session_creds`);
    /// `io::tests::placement_parity` pins the two together.
    pub fn projects_credentials(&self, opted_in: bool) -> bool {
        match self {
            RepoJobSite::InNamespace => opted_in,
            RepoJobSite::Central { .. } => false,
        }
    }

    /// The namespace the Job lives in, given its owner's namespace.
    pub fn namespace<'a>(&'a self, owner_ns: &'a str) -> &'a str {
        match self {
            RepoJobSite::InNamespace => owner_ns,
            RepoJobSite::Central { namespace } => namespace,
        }
    }

    /// Whether the mover runs outside its owner's namespace.
    pub fn is_central(&self) -> bool {
        matches!(self, RepoJobSite::Central { .. })
    }

    /// Whether a Job found under this run's name, or by its selector, belongs
    /// to someone else. `carries_owner_uid` is whether it carries this owner's
    /// UID label. Central and in-namespace Jobs share the operator namespace,
    /// so an in-namespace owner must never act on a central Job, and a central
    /// owner only on a Job that names it.
    pub fn is_foreign(&self, meta: &kube::core::ObjectMeta, carries_owner_uid: bool) -> bool {
        match self {
            RepoJobSite::InNamespace => has_central_mark(meta),
            RepoJobSite::Central { .. } => !carries_owner_uid,
        }
    }
}

/// The site a run that has not launched yet should use. A pinned site always
/// wins. An unpinned run that already staged in its own namespace stays there:
/// the repository's `execution` was switched mid-run, and moving now would
/// strand that stage.
pub fn wants_central(pinned: &MoverSite, mode: ExecutionMode, already_staged: bool) -> bool {
    match (pinned, mode) {
        (MoverSite::Central(_), _) => true,
        (MoverSite::InNamespace, ExecutionMode::Central) => !already_staged,
        (MoverSite::InNamespace, ExecutionMode::InNamespace) => false,
    }
}

/// Whether the Job `job_name` in `namespace` is a central mover Job, which an
/// in-namespace run of that name must not delete. Central Jobs exist only in the
/// operator namespace, so every other namespace answers `false` without a read.
pub async fn is_another_runs_central_job(
    client: &kube::Client,
    operator_namespace: Option<&str>,
    namespace: &str,
    job_name: &str,
) -> Result<bool> {
    if operator_namespace != Some(namespace) {
        return Ok(false);
    }
    let jobs: Api<k8s_openapi::api::batch::v1::Job> = Api::namespaced(client.clone(), namespace);
    Ok(jobs
        .get_opt(job_name)
        .await?
        .is_some_and(|job| MoverSite::InNamespace.is_foreign(&job.metadata, "")))
}
