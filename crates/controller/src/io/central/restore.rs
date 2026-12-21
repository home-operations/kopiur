//! Central execution of a populator `Restore`: where its prime PVCs and
//! mover Jobs live, their marks, refusals, and reaping.

use super::*;

use k8s_openapi::api::core::v1::PersistentVolumeClaim;

use kopiur_api::ExecutionMode;

/// Where a populator restore's prime PVCs and mover Jobs live.
///
/// A populator restore fills a temporary "prime" PVC and then hands its
/// `PersistentVolume` to the PVC that claimed the `Restore`. A
/// `PersistentVolume` is cluster-scoped, so the prime PVC and the mover need not
/// be in the claim's namespace: under central execution they are in the operator
/// namespace, and nothing but the finished volume enters the workload namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreSite {
    /// The `Restore`'s own namespace; artifacts are owner-referenced to it.
    InNamespace,
    /// The operator namespace (`execution.mode: Central`).
    Central {
        /// The namespace the prime PVCs and mover Jobs live in.
        namespace: String,
    },
}

impl RestoreSite {
    /// The site a restore already committed to, read from `status.execution`.
    /// No pin means in-namespace: the pin is written before any central object
    /// is created.
    pub fn pinned(status: Option<&kopiur_api::RestoreStatus>) -> RestoreSite {
        match status.and_then(|s| s.execution.as_ref()) {
            Some(execution) => RestoreSite::Central {
                namespace: execution.namespace.clone(),
            },
            None => RestoreSite::InNamespace,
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
            RestoreSite::InNamespace => opted_in,
            RestoreSite::Central { .. } => false,
        }
    }

    /// The namespace of the prime PVCs, the mover Jobs and their pods.
    pub fn namespace<'a>(&'a self, restore_ns: &'a str) -> &'a str {
        match self {
            RestoreSite::InNamespace => restore_ns,
            RestoreSite::Central { namespace } => namespace,
        }
    }

    /// Whether an object found under one of this restore's names belongs to
    /// some other run (see [`MoverSite::is_foreign`], whose rule this mirrors).
    pub fn is_foreign(&self, meta: &kube::core::ObjectMeta, restore_uid: &str) -> bool {
        match self {
            RestoreSite::InNamespace => has_central_mark(meta),
            RestoreSite::Central { .. } => !is_restores(meta, restore_uid),
        }
    }
}

/// Whether a central object carries this `Restore`'s UID.
pub fn is_restores(meta: &kube::core::ObjectMeta, restore_uid: &str) -> bool {
    meta.labels
        .as_ref()
        .and_then(|l| l.get(CENTRAL_RESTORE_UID_LABEL))
        .is_some_and(|v| v == restore_uid)
}

/// Mark `meta` as a central object of the `Restore` `restore_ns/restore_name`
/// and drop the owner reference a cross-namespace object must not carry.
pub fn mark_central_restore(
    meta: &mut kube::core::ObjectMeta,
    restore_ns: &str,
    restore_name: &str,
    restore_uid: &str,
) {
    meta.owner_references = None;
    meta.labels.get_or_insert_with(BTreeMap::new).insert(
        CENTRAL_RESTORE_UID_LABEL.to_string(),
        restore_uid.to_string(),
    );
    meta.annotations.get_or_insert_with(BTreeMap::new).insert(
        CENTRAL_RESTORE_ANNOTATION.to_string(),
        format!("{restore_ns}/{restore_name}"),
    );
}

/// Whether a populator restore that has not committed to a site yet runs
/// centrally. A pinned restore stays central. An unpinned one that already
/// created artifacts beside its claims stays there: the repository's
/// `execution` was switched afterwards, and moving now would strand them.
pub fn restore_wants_central(
    pinned: &RestoreSite,
    mode: ExecutionMode,
    started_in_namespace: bool,
) -> bool {
    match (pinned, mode) {
        (RestoreSite::Central { .. }, _) => true,
        (RestoreSite::InNamespace, ExecutionMode::Central) => !started_in_namespace,
        (RestoreSite::InNamespace, ExecutionMode::InNamespace) => false,
    }
}

/// Why a run pinned to a central site cannot launch against `kind`, if it
/// cannot. `subject`/`name` name the run's object for the message.
///
/// A central mover takes the repository's credential Secrets and a filesystem
/// repository's PVC from the operator namespace BY NAME. Those names must come
/// from a `ClusterRepository`, which only a cluster administrator can write. A
/// namespaced `Repository` is tenant-authored: honoring one here would let a
/// tenant point a mover at any Secret or PVC in the operator namespace. The pin
/// outlives edits of the run's repository reference, so this is checked at
/// every launch, not only when the site is chosen.
pub fn central_repository_refusal(
    site: &RestoreSite,
    kind: kopiur_api::common::RepositoryKind,
    subject: &str,
    name: &str,
) -> Option<String> {
    use kopiur_api::common::RepositoryKind;
    match (site, kind) {
        (RestoreSite::InNamespace, _)
        | (RestoreSite::Central { .. }, RepositoryKind::ClusterRepository) => None,
        (RestoreSite::Central { namespace }, RepositoryKind::Repository) => Some(format!(
            "{subject} `{name}` runs its mover centrally, in namespace `{namespace}`, but its \
             repository now resolves to a namespaced Repository. Central execution only serves \
             a ClusterRepository, because the mover takes the repository's Secrets and volumes \
             from that namespace. Fix: point it back at the ClusterRepository, or delete it and \
             create a new {subject}"
        )),
    }
}

/// The namespace whose privileged-movers opt-in an elevated mover still lacks,
/// if any. The workload namespace must consent, as always. A central mover pod
/// runs in `mover_ns` instead, so that namespace must consent as well: one
/// namespace cannot opt another into privileged pods.
pub async fn privileged_opt_in_missing(
    client: &kube::Client,
    workload_ns: &str,
    mover_ns: &str,
) -> Result<Option<String>> {
    for ns in privileged_consent_namespaces(workload_ns, mover_ns) {
        if !crate::io::mover::namespace_allows_privileged_movers(client, ns).await? {
            return Ok(Some(ns.to_string()));
        }
    }
    Ok(None)
}

/// The namespaces that must each opt in to an elevated mover: the workload's,
/// then the mover's when it is a different one.
pub fn privileged_consent_namespaces<'a>(workload_ns: &'a str, mover_ns: &'a str) -> Vec<&'a str> {
    if workload_ns == mover_ns {
        vec![workload_ns]
    } else {
        vec![workload_ns, mover_ns]
    }
}

/// Delete every central object of the `Restore` with UID `restore_uid`: its
/// mover Jobs (their pods cascade), its prime PVCs, and its persistent cache
/// PVCs. Called from the
/// `Restore`'s finalizer, because no owner reference reaches these objects.
/// Idempotent and 404-tolerant.
pub async fn reap_central_restore(
    client: &kube::Client,
    central_ns: &str,
    restore_uid: &str,
) -> Result<()> {
    let selector = format!("{CENTRAL_RESTORE_UID_LABEL}={restore_uid}");
    let params = kube::api::ListParams::default().labels(&selector);
    let jobs: Api<k8s_openapi::api::batch::v1::Job> = Api::namespaced(client.clone(), central_ns);
    delete_all_exact(&jobs, &params).await?;
    let claims: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), central_ns);
    delete_all_exact(&claims, &params).await?;
    Ok(())
}
