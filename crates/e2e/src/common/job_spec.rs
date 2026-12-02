//! Reading what the operator rendered into a mover Job: the work spec, security
//! contexts and named volumes.

use super::*;

/// The env var carrying a mover run's inline work-spec JSON — the controller↔
/// mover contract these tests assert at the wire level, so it is a deliberate
/// LITERAL here (an accidental rename in either crate must fail this suite).
#[allow(dead_code)] // each test binary compiles `common` separately; not all use it
pub const WORK_SPEC_ENV: &str = "KOPIUR_WORK_SPEC";

/// Extract + parse the inline work-spec JSON from a mover Job's pod env. The
/// spec rides the Job itself (#224 — no per-run ConfigMap exists), so this
/// reads the full controller→mover contract from the one run object, which
/// outlives the run by its `ttlSecondsAfterFinished` — no race with completion.
#[allow(dead_code)]
pub fn work_spec_json_from_job(job: &Job) -> serde_json::Value {
    let raw = job
        .spec
        .as_ref()
        .and_then(|s| s.template.spec.as_ref())
        .and_then(|p| p.containers.first())
        .and_then(|c| c.env.as_ref())
        .and_then(|env| env.iter().find(|e| e.name == WORK_SPEC_ENV))
        .and_then(|e| e.value.clone())
        .expect("mover Job carries the inline work-spec env");
    serde_json::from_str(&raw).expect("work-spec env parses as JSON")
}

/// Wait for the mover Job named `name` and return its parsed work-spec JSON.
#[allow(dead_code)]
pub async fn wait_for_work_spec_json(jobs: &Api<Job>, name: &str) -> serde_json::Value {
    let job = wait_for_job(jobs, name).await;
    work_spec_json_from_job(&job)
}

/// The mover container's container-level `securityContext` from a Job's pod template.
pub fn job_container_sc(job: &Job) -> Option<k8s_openapi::api::core::v1::SecurityContext> {
    job.spec
        .as_ref()
        .and_then(|s| s.template.spec.as_ref())
        .and_then(|p| p.containers.first())
        .and_then(|c| c.security_context.clone())
}

/// The mover pod-level `securityContext` from a Job's pod template.
pub fn job_pod_sc(job: &Job) -> Option<k8s_openapi::api::core::v1::PodSecurityContext> {
    job.spec
        .as_ref()
        .and_then(|s| s.template.spec.as_ref())
        .and_then(|p| p.security_context.clone())
}

/// The named `Volume` from a Job's pod template, or `None` if absent. Used to assert
/// how a mover volume was provisioned (emptyDir vs sized ephemeral PVC + class).
pub fn job_named_volume(job: &Job, name: &str) -> Option<k8s_openapi::api::core::v1::Volume> {
    job.spec
        .as_ref()
        .and_then(|s| s.template.spec.as_ref())
        .and_then(|p| p.volumes.as_ref())
        .and_then(|vols| vols.iter().find(|v| v.name == name))
        .cloned()
}

/// The deep-verify scratch `Volume` (named `scratch`) — see [`job_named_volume`].
pub fn job_scratch_volume(job: &Job) -> Option<k8s_openapi::api::core::v1::Volume> {
    job_named_volume(job, "scratch")
}

/// The kopia cache `Volume` (named `kopia-cache`) — see [`job_named_volume`].
pub fn job_cache_volume(job: &Job) -> Option<k8s_openapi::api::core::v1::Volume> {
    job_named_volume(job, "kopia-cache")
}

/// The `(storageClassName, capacity)` of a `Volume`'s ephemeral `volumeClaimTemplate`,
/// or `None` if the volume is not a sized ephemeral PVC (e.g. an `emptyDir`).
pub fn ephemeral_class_and_capacity(
    vol: &k8s_openapi::api::core::v1::Volume,
) -> Option<(Option<String>, Option<String>)> {
    let spec = &vol.ephemeral.as_ref()?.volume_claim_template.as_ref()?.spec;
    let capacity = spec
        .resources
        .as_ref()
        .and_then(|r| r.requests.as_ref())
        .and_then(|m| m.get("storage"))
        .map(|q| q.0.clone());
    Some((spec.storage_class_name.clone(), capacity))
}

/// Assert a rendered mover container securityContext STILL carries the hardened
/// `capabilities.drop:[ALL]` + `seccompProfile: RuntimeDefault` — the de-hardening
/// regression guard (ADR-0004 §2): a partial `moverDefaults`/`mover` override must
/// never wipe the hardened base.
pub fn assert_hardening_survives(sc: &k8s_openapi::api::core::v1::SecurityContext, ctx: &str) {
    let drops = sc
        .capabilities
        .as_ref()
        .and_then(|c| c.drop.clone())
        .unwrap_or_default();
    assert!(
        drops.iter().any(|d| d == "ALL"),
        "{ctx}: hardened capabilities.drop:[ALL] must survive the merge, got {drops:?}"
    );
    assert_eq!(
        sc.seccomp_profile.as_ref().map(|s| s.type_.as_str()),
        Some("RuntimeDefault"),
        "{ctx}: hardened seccompProfile: RuntimeDefault must survive the merge"
    );
}
