//! Retirement: a claim is first marked retired, then deleted only once the grace
//! has elapsed and no mover Job still mounts it.

use crate::error::{Error, Result};
use crate::io::{self};
use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use kube::api::ListParams;
use kube::{Api, ResourceExt};

/// How long a retired claim is kept before it can be deleted.
///
/// A run reads its claim in [`io::ensure_cache_pvc`] and creates its Job a few
/// API calls later, in the same reconcile pass. A run that read the claim just
/// before it was retired has no Job yet. After this long it has one, and the
/// Job check in [`retire_and_delete`] sees it.
pub const RETIRE_GRACE_SECS: i64 = 60;

/// When `meta` was retired (unix seconds), read off
/// [`io::CACHE_RETIRED_ANNOTATION`]. `None` for a claim that is not retired, or
/// whose mark is not a time. Pure.
pub fn retired_at(meta: &kube::core::ObjectMeta) -> Option<i64> {
    let value = meta
        .annotations
        .as_ref()?
        .get(io::CACHE_RETIRED_ANNOTATION)?;
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|t| t.timestamp())
}

/// Whether a claim retired at `retired_at` has been kept for
/// [`RETIRE_GRACE_SECS`]. Pure.
pub fn grace_elapsed(retired_at: i64, now: i64) -> bool {
    now - retired_at >= RETIRE_GRACE_SECS
}

/// Whether one of `jobs` can still start a pod that mounts the claim named
/// `claim`: its pod template mounts the claim, and it is neither finished nor
/// being deleted. A Job with retries left starts a new pod after an attempt
/// fails, long after the `Snapshot` it serves reported that failure. Pure.
pub fn claim_has_a_job(jobs: &[k8s_openapi::api::batch::v1::Job], claim: &str) -> bool {
    jobs.iter().any(|job| {
        job.metadata.deletion_timestamp.is_none()
            && io::mover_job_terminal(job).is_none()
            && job_mounts(job, claim)
    })
}

/// Whether the pod template of `job` mounts the claim named `claim`. Pure.
fn job_mounts(job: &k8s_openapi::api::batch::v1::Job, claim: &str) -> bool {
    job.spec
        .as_ref()
        .and_then(|s| s.template.spec.as_ref())
        .is_some_and(|s| kopiur_api::secctx_compat::pod_spec_mounts_claim(s, claim))
}

/// The FINISHED Jobs among `jobs` whose pod template mounts the claim named
/// `claim`. Their pods are what still holds the claim once [`claim_has_a_job`]
/// is false ([`release_claim`]). Pure.
pub fn finished_jobs_of_claim<'a>(
    jobs: &'a [k8s_openapi::api::batch::v1::Job],
    claim: &str,
) -> Vec<&'a k8s_openapi::api::batch::v1::Job> {
    jobs.iter()
        .filter(|job| io::mover_job_terminal(job).is_some() && job_mounts(job, claim))
        .collect()
}

/// Whether `pod` is controlled by the Job with the UID `job_uid`. The job-name
/// label alone is not enough: a Job that replaced the finished one under the
/// same name gives its live pods the same label. Pure.
pub fn pod_is_of_job(pod: &k8s_openapi::api::core::v1::Pod, job_uid: &str) -> bool {
    pod.metadata
        .owner_references
        .iter()
        .flatten()
        .any(|owner| owner.controller == Some(true) && owner.uid == job_uid)
}

/// Delete the pods of the finished mover Jobs `finished` in `namespace`, so
/// that the claim they mounted can actually go.
///
/// Kubernetes keeps a deleted PVC (`Terminating`) while ANY pod object
/// references it, finished or not. A finished mover pod stays until the TTL of
/// its Job, one hour by default. Without this, a deleted cache claim would stay
/// that long, and every run in that time would find it leaving and use a
/// per-run volume. The Jobs themselves stay. The same is done for a staged
/// source PVC (`io::cleanup_staged_source`), and for the same reason: list +
/// delete by name, because the controller holds `delete` and `list` on pods and
/// not `deletecollection`.
async fn release_claim(
    client: &kube::Client,
    namespace: &str,
    finished: &[&k8s_openapi::api::batch::v1::Job],
) -> Result<()> {
    use k8s_openapi::api::core::v1::Pod;
    let pods: Api<Pod> = Api::namespaced(client.clone(), namespace);
    for job in finished {
        let Some(job_uid) = job.uid() else { continue };
        let of_job = ListParams::default()
            .labels(&format!("batch.kubernetes.io/job-name={}", job.name_any()));
        let listed = pods.list(&of_job).await?.items;
        for pod in listed.iter().filter(|pod| pod_is_of_job(pod, &job_uid)) {
            io::delete_exact(&pods, &pod.metadata).await?;
        }
    }
    Ok(())
}

/// Mark `pvc` as retired ([`io::CACHE_RETIRED_ANNOTATION`]), so that no run
/// mounts it from now on, and return when it was retired (unix seconds). An
/// existing mark is kept. The patch carries the UID of `pvc`, so it can only
/// mark the claim that was read. `None` when that claim is gone or was
/// replaced.
async fn retire_claim(
    api: &Api<PersistentVolumeClaim>,
    pvc: &PersistentVolumeClaim,
    now: i64,
) -> Result<Option<i64>> {
    if let Some(at) = retired_at(&pvc.metadata) {
        return Ok(Some(at));
    }
    let stamp = chrono::DateTime::from_timestamp(now, 0)
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339();
    let patch = serde_json::json!({
        "metadata": {
            "uid": pvc.metadata.uid,
            "annotations": { io::CACHE_RETIRED_ANNOTATION: stamp },
        },
    });
    match api
        .patch(
            &pvc.name_any(),
            &kube::api::PatchParams::default(),
            &kube::api::Patch::Merge(&patch),
        )
        .await
    {
        Ok(_) => Ok(Some(now)),
        Err(kube::Error::Api(e)) if e.code == 404 || io::refused_for_uid(&e) => Ok(None),
        Err(e) => Err(Error::Kube(e)),
    }
}

/// What [`retire_and_delete`] did with the claims it was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Retirement {
    /// Claims whose delete was accepted.
    pub deleted: usize,
    /// Claims that are retired and still kept: their grace period is not over,
    /// a Job that mounts them is not finished, or their volume is still
    /// attached. The caller comes back later.
    pub waiting: usize,
}

/// Delete persistent cache `claims` without taking one from under a mover.
///
/// Kubernetes only protects a claim from deletion while a SCHEDULED pod mounts
/// it. A pod that is not scheduled yet, the next pod of a Job with retries
/// left, and a run that picked the claim but has not created its Job yet are
/// all unprotected: delete the claim, and that pod waits for a PVC that does
/// not exist until its startup deadline fails the run. So a claim goes in
/// three steps, each of which a later call continues:
///
/// 1. **Retire it.** From then on no run mounts it
///    ([`io::CachePvcClaim::Terminating`]).
/// 2. **Keep it for [`RETIRE_GRACE_SECS`].** A run that read the claim before
///    step 1 creates its Job in that time.
/// 3. **Delete it once no unfinished Job mounts it** ([`claim_has_a_job`]),
///    together with the pods of the finished Jobs that mounted it
///    ([`release_claim`]): Kubernetes keeps a PVC while any pod object
///    references it. A claim whose volume is still attached waits for the
///    detach first ([`io::claim_detach_gate`]).
///
/// The test is about the claim, not about the `Snapshot`s of its policy: a
/// `Snapshot` can reference a policy of another namespace without the policy
/// label, it reports `Failed` while its Job still has retries, and the runs
/// that start after step 1 do not mount the claim at all.
///
/// `now` is the decision clock (unix seconds).
pub async fn retire_and_delete(
    client: &kube::Client,
    claims: &[(Api<PersistentVolumeClaim>, PersistentVolumeClaim)],
    now: i64,
) -> Result<Retirement> {
    use k8s_openapi::api::batch::v1::Job;
    let managed = ListParams::default().labels(&format!(
        "{}={}",
        crate::consts::MANAGED_BY_LABEL,
        crate::consts::MANAGED_BY_VALUE
    ));
    // The Jobs of each namespace, listed at most once, and only after a claim
    // of that namespace finished its grace period.
    let mut jobs: std::collections::HashMap<String, Vec<Job>> = std::collections::HashMap::new();
    let mut outcome = Retirement::default();
    for (api, pvc) in claims {
        let Some(retired) = retire_claim(api, pvc, now).await? else {
            continue;
        };
        if !grace_elapsed(retired, now) {
            outcome.waiting += 1;
            continue;
        }
        let namespace = pvc.namespace().unwrap_or_default();
        if !jobs.contains_key(&namespace) {
            let listed = Api::<Job>::namespaced(client.clone(), &namespace)
                .list(&managed)
                .await?
                .items;
            jobs.insert(namespace.clone(), listed);
        }
        let (jobs, claim) = (&jobs[&namespace], pvc.name_any());
        if claim_has_a_job(jobs, &claim) {
            outcome.waiting += 1;
            continue;
        }
        release_claim(client, &namespace, &finished_jobs_of_claim(jobs, &claim)).await?;
        // No unfinished Job mounts the claim, so nothing starts another pod on
        // it. Its volume is detached only after the pods above are gone, and a
        // PV released before that makes the CSI provisioner log
        // `VolumeFailedDelete` (#784).
        match io::claim_detach_gate(client, api, pvc, now).await {
            io::DetachWait::Wait => {
                outcome.waiting += 1;
                continue;
            }
            io::DetachWait::DeleteNow | io::DetachWait::TimedOut { .. } => {}
        }
        if delete_claim(api, pvc).await? {
            outcome.deleted += 1;
        }
    }
    Ok(outcome)
}

/// Delete `pvc` exactly (its UID is a precondition). `true` when the delete was
/// accepted; a claim that is gone or was replaced is not an error.
pub(super) async fn delete_claim(
    api: &Api<PersistentVolumeClaim>,
    pvc: &PersistentVolumeClaim,
) -> Result<bool> {
    match api
        .delete(&pvc.name_any(), &io::delete_exactly(&pvc.metadata))
        .await
    {
        Ok(_) => Ok(true),
        Err(kube::Error::Api(e)) if e.code == 404 || e.code == 409 => Ok(false),
        Err(e) => Err(Error::Kube(e)),
    }
}
