//! The pin mover Job: finding it (in-namespace or central), its placement and
//! naming, and whether one may still exist or is still wanted.

use k8s_openapi::api::batch::v1::Job;
use kube::{Api, ResourceExt};

use kopiur_api::Snapshot;

use crate::context::Context;
use crate::error::{Error, Result};
use crate::io::{self, ResolvedRepository};

/// A pin Job this Snapshot already has, and where it was found.
pub(super) struct FoundPinJob {
    /// The Job's namespace: the Snapshot's own, or the operator namespace.
    namespace: String,
    /// The Job's name.
    name: String,
    pub(super) job: Job,
    /// Where it was found, which decides how it is deleted.
    site: io::RepoJobSite,
}

impl FoundPinJob {
    /// Delete the Job once its outcome is consumed.
    ///
    /// An in-namespace pin goes the way every in-namespace mover run does,
    /// which also removes a legacy same-named ConfigMap. A central pin never
    /// had one, and the operator namespace is shared: only the Job this run
    /// verified as its own is deleted, by UID.
    pub(super) async fn consume(&self, client: &kube::Client) -> Result<()> {
        match &self.site {
            io::RepoJobSite::InNamespace => {
                io::delete_mover_run(client, &self.namespace, &self.name).await
            }
            io::RepoJobSite::Central { namespace } => {
                let jobs: Api<Job> = Api::namespaced(client.clone(), namespace);
                // Gone already, or replaced by another object of that name: done.
                io::delete_exact(&jobs, &self.job.metadata).await
            }
        }
    }
}

/// This Snapshot's existing pin Job, at either site.
///
/// Both places are looked in, whatever the repository says now: its
/// `execution` can change while a pin Job runs, and that Job is still this
/// Snapshot's. In the Snapshot's own namespace the pre-#547 uncapped name is
/// tried first, so an upgrade finishes an in-flight pin instead of starting a
/// second one.
pub(super) async fn find_pin_job(
    ctx: &Context,
    backup: &Snapshot,
    namespace: &str,
    name: &str,
) -> Result<Option<FoundPinJob>> {
    let (current, legacy) = pin_job_names(name);
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), namespace);
    for candidate in legacy.into_iter().chain([current]) {
        if let Some(job) = job_api.get_opt(&candidate).await? {
            return Ok(Some(FoundPinJob {
                namespace: namespace.to_string(),
                name: candidate,
                job: own_pin_job(&io::RepoJobSite::InNamespace, job, backup)?,
                site: io::RepoJobSite::InNamespace,
            }));
        }
    }
    let Some(site) = central_pin_site(ctx, namespace, name) else {
        return Ok(None);
    };
    let central_api: Api<Job> = Api::namespaced(ctx.client.clone(), &site.namespace);
    let Some(job) = central_api.get_opt(&site.job_name).await? else {
        return Ok(None);
    };
    let owner_site = io::RepoJobSite::Central {
        namespace: site.namespace.clone(),
    };
    Ok(Some(FoundPinJob {
        job: own_pin_job(&owner_site, job, backup)?,
        namespace: site.namespace,
        name: site.job_name,
        site: owner_site,
    }))
}

/// Where a NEW pin Job for `namespace/name` goes: the site, the Job's
/// namespace and its name. A pin reads only the repository, so under
/// `execution.mode: Central` its Job runs in the operator namespace and the
/// credentials stay there.
pub(super) fn pin_job_place(
    ctx: &Context,
    repo: &ResolvedRepository,
    namespace: &str,
    name: &str,
) -> Result<(io::RepoJobSite, String, String)> {
    let site = io::RepoJobSite::of(
        repo.kind,
        repo.execution,
        ctx.operator_namespace.as_deref(),
        matches!(ctx.watch_scope, crate::config::WatchScope::Namespaced(_)),
    )
    .map_err(|(_, message)| {
        Error::Validation(format!(
            "the pin cannot run: {message}. The pin retries on the next reconcile"
        ))
    })?;
    let (job_ns, job_name) = match &site {
        io::RepoJobSite::InNamespace => (namespace.to_string(), pin_job_names(name).0),
        io::RepoJobSite::Central { namespace: central } => {
            (central.clone(), central_pin_job_name(namespace, name))
        }
    };
    Ok((site, job_ns, job_name))
}

/// The identity a repository-only mover Job runs as at `site`, with its RBAC
/// ensured. `namespace` is the owning CR's: a central mover runs in the
/// operator namespace and patches a status there, so its identity spans both.
pub(crate) async fn repo_job_identity(
    ctx: &Context,
    site: &io::RepoJobSite,
    namespace: &str,
    repo: &ResolvedRepository,
) -> Result<io::MoverRunIdentity> {
    match site {
        io::RepoJobSite::InNamespace => {
            io::ensure_mover_identity(
                &ctx.client,
                namespace,
                &[&repo.backend],
                ctx.mover_service_account.as_deref(),
                ctx.mover_role_kind.as_str(),
                &ctx.mover_clusterrole,
            )
            .await
        }
        io::RepoJobSite::Central { namespace: central } => {
            io::ensure_central_mover_identity(
                &ctx.client,
                central,
                namespace,
                &[&repo.backend],
                &ctx.mover_clusterrole,
            )
            .await
        }
    }
}

/// Delete this Snapshot's central Jobs: its backup mover (their pods cascade)
/// and its pin mover, if one can exist. Neither has an owner reference, so the
/// garbage collector never reaches them.
pub(super) async fn delete_central_jobs(
    ctx: &Context,
    backup: &Snapshot,
    site: &io::MoverSite,
    namespace: &str,
    name: &str,
    uid: &str,
) -> Result<()> {
    match site {
        io::MoverSite::Central(central) => {
            io::delete_central_job(&ctx.client, central, uid).await?
        }
        io::MoverSite::InNamespace => {}
    }
    if !pin_job_may_exist(backup) {
        return Ok(());
    }
    match central_pin_site(ctx, namespace, name) {
        Some(pin) => io::delete_central_job(&ctx.client, &pin, uid).await,
        None => Ok(()),
    }
}

/// Where the central pin Job of `namespace/name` lives, when this install can
/// run movers centrally at all. The name is the central form of `<name>-pin`
/// (it carries a hash of the namespace), so it never meets the backup Job's.
pub(super) fn central_pin_site(
    ctx: &Context,
    namespace: &str,
    name: &str,
) -> Option<io::CentralSite> {
    let central = io::central_namespace(
        ctx.operator_namespace.as_deref(),
        matches!(ctx.watch_scope, crate::config::WatchScope::Namespaced(_)),
    )
    .ok()?;
    Some(io::CentralSite {
        job_name: central_pin_job_name(namespace, name),
        namespace: central,
    })
}

/// The central pin Job's name: `<name>-pin`, cut to fit, plus a hash of the
/// owner.
///
/// The hash input carries a `pin:` domain. Without it this would be the
/// central BACKUP Job name of a Snapshot that is itself named `<name>-pin`,
/// and each of the two Jobs would block the other as a foreign object. A
/// namespace cannot contain `:`, so no backup's `<namespace>/<name>` input
/// equals a pin's.
pub(crate) fn central_pin_job_name(namespace: &str, name: &str) -> String {
    let hash = crate::naming::wide_hash(&format!("pin:{namespace}/{name}"));
    let keep = kopiur_api::consts::JOB_NAME_MAX - (hash.len() + 1);
    let prefix: String = format!("{name}-pin").chars().take(keep).collect();
    format!("{}-{hash}", prefix.trim_end_matches(['-', '.']))
}

/// `job` if it is this Snapshot's pin Job, else the name-conflict error.
/// Central and in-namespace Jobs share the operator namespace, so a Job found
/// under this pin's name can be another Snapshot's: consuming it would record
/// that Snapshot's pin state as this one's.
pub(super) fn own_pin_job(site: &io::RepoJobSite, job: Job, backup: &Snapshot) -> Result<Job> {
    let ours = io::is_ours(&job.metadata, &backup.uid().unwrap_or_default());
    if site.is_foreign(&job.metadata, ours) {
        return Err(Error::MissingDependency(io::name_conflict_message(
            "Job",
            &job.namespace().unwrap_or_default(),
            &job.name_any(),
        )));
    }
    Ok(job)
}

/// The `SnapshotPin` mover Job's name for the `Snapshot` named `snapshot` —
/// `<snapshot>-pin` capped to [`kopiur_api::consts::JOB_NAME_MAX`] (#547) — and,
/// when that differs, the uncapped pre-#547 name an in-flight pin Job may still
/// carry (looked up first, so an upgrade never launches a second pin mover).
pub(crate) fn pin_job_names(snapshot: &str) -> (String, Option<String>) {
    let full = format!("{snapshot}-pin");
    let current = crate::naming::capped_job_name(&full);
    let legacy = crate::naming::legacy_job_name(&full, &current);
    (current, legacy)
}

/// Whether a `{name}-pin` mover Job may exist for this Snapshot — the cheap,
/// cache-only gate for the steady-state pin-Job lookup. True once anything pin
/// ever happened: `spec.pin` set, `status.pinned` recorded, or the `Pinned`
/// condition present (upserted BEFORE every pin Job is applied, so a mover
/// spawned for a since-reverted `spec.pin` is still findable).
pub(super) fn pin_job_may_exist(backup: &Snapshot) -> bool {
    backup.spec.pin
        || backup.status.as_ref().is_some_and(|s| {
            s.pinned.is_some()
                || s.conditions
                    .iter()
                    .any(|c| c.type_ == crate::consts::PINNED_CONDITION)
        })
}

/// The pin state a `{name}-pin` Job was spawned to apply, from
/// [`crate::consts::PIN_TARGET_ANNOTATION`]. `None` for a legacy Job from an
/// operator version that didn't stamp it (its outcome can't be attributed, so
/// it is consumed without recording).
pub(super) fn pin_job_target(job: &Job) -> Option<bool> {
    job.metadata
        .annotations
        .as_ref()?
        .get(crate::consts::PIN_TARGET_ANNOTATION)?
        .parse()
        .ok()
}
