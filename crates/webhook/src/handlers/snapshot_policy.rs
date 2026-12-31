//! `SnapshotPolicy` admission: shared validation, tenancy over every referenced
//! repository, the identity-collision and fork-on-edit guards.

use kopiur_api as api;

use api::error::IdentityError;
use api::snapshot_policy::SnapshotPolicySpec;

use super::decode::{
    decode_object_spec, decode_old_spec, decode_old_status, object_name, raw_object,
};
use super::response::with_warnings;
use super::server_access::refuse_policy_repositories;
use super::tenancy_gate::{DenialPrefix, apply_tenancy, tenancy_for};
use crate::error::{AdmissionError, AdmissionResult};
use kube::Client;
use kube::core::DynamicObject;
use kube::core::admission::{AdmissionRequest, AdmissionResponse, Operation};

// --- SnapshotPolicy -----------------------------------------------------------

pub(super) async fn handle_snapshot_policy(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: SnapshotPolicySpec = decode_object_spec(obj, "SnapshotPolicy")?;

    let mut errs = api::validate::validate_backup_config(&spec);
    // Admission-ONLY extras (see `api::validate::admission`): rules that tighten a
    // pre-existing field, kept out of the shared aggregate the reconciler re-runs
    // so they refuse the next bad edit without bricking a stored CR.
    errs.extend(api::validate::validate_backup_config_admission_extras(
        &spec,
    ));
    let old_spec = decode_old_spec::<SnapshotPolicySpec>(req);
    errs.extend(api::validate::validate_cache_legacy_budgets_for(
        &spec,
        old_spec.as_ref(),
    ));
    // #708: the legacy `extraArgs` predates the kopia flag table, so it is only
    // checked when this apply changes it (stored objects keep running).
    errs.extend(api::validate::validate_legacy_extra_args(
        &spec,
        old_spec.as_ref(),
    ));
    if !errs.is_empty() {
        return Err(AdmissionError::Invalid(errs));
    }

    // ClusterRepository tenancy (fail closed). namespace comes from the request.
    // Looped over every referenced repository: for the single-repo shape this
    // is exactly the old one-ref check; the multi-repo shape gets
    // any-denies-fails semantics — one non-permitted ClusterRepository member
    // refuses the whole policy.
    let mut warnings = Vec::new();
    let repo_field = if api::is_multi_repo(&spec) {
        "spec.repositories"
    } else {
        "spec.repository"
    };
    for rref in api::repository_refs(&spec) {
        apply_tenancy(
            tenancy_for(rref, req.namespace.as_deref(), client).await,
            rref,
            repo_field,
            DenialPrefix::Bare,
            &mut warnings,
        )?;
    }

    refuse_policy_repositories(req, &spec, client).await?;

    // Identity-collision detection (ADR-0005 §6): reject a SnapshotPolicy whose
    // resolved `username@hostname[:path]` identity collides with an already-admitted
    // policy's identity in the same repository — two recipes must not interleave
    // snapshots into one kopia identity. The IO is best-effort (fails open), so a
    // transient list/get error never wedges an apply.
    if let Some(ns) = req.namespace.as_deref() {
        let name = object_name(req, obj);
        if let Some(collision) = crate::identity_collision::check_identity_collision(
            client,
            name,
            ns,
            &spec,
            obj.metadata.labels.as_ref(),
            obj.metadata.annotations.as_ref(),
        )
        .await
        {
            return Err(AdmissionError::Invalid(vec![
                IdentityError::IdentityCollision {
                    identity: collision.identity,
                    conflict: collision.conflict,
                    repo: collision.repo_key,
                }
                .into(),
            ]));
        }
    }

    // Fork-on-edit guard: on UPDATE, reject a change that would re-identify a policy
    // with existing snapshot history (orphaning the old kopia source) unless it is
    // acknowledged with the allow-identity-change annotation. Reads the old object's
    // pinned identity/per-repo baselines + history; degrades to allow when it can't
    // decide confidently. Non-blocking warnings (e.g. a repository removed from a
    // policy with history) ride the allowed response.
    if req.operation == Operation::Update
        && let (Some(old_spec), Some(old_status)) = (
            old_spec.as_ref(),
            decode_old_status::<api::snapshot_policy::SnapshotPolicyStatus>(req),
        )
    {
        let name = object_name(req, obj);
        let ns = req.namespace.as_deref().unwrap_or_default();
        let old_meta = req.old_object.as_ref().map(|o| &o.metadata);
        let outcome = crate::identity_fork::check_identity_fork(
            client,
            name,
            ns,
            &spec,
            obj.metadata.labels.as_ref(),
            obj.metadata.annotations.as_ref(),
            old_spec,
            &old_status,
            old_meta.and_then(|m| m.labels.as_ref()),
            old_meta.and_then(|m| m.annotations.as_ref()),
        )
        .await;
        if let Some(err) = outcome.error {
            return Err(AdmissionError::Invalid(vec![err]));
        }
        warnings.extend(outcome.warnings);
    }

    warnings.extend(
        spec.mover
            .as_ref()
            .and_then(|m| m.privileged_mode_warning(api::common::MoverOperation::Backup)),
    );
    // Best-effort, non-blocking securityContext-compatibility warning (the earliest surface).
    warnings.extend(
        crate::secctx::backup_warnings(
            client,
            req.namespace.as_deref(),
            spec.mover.as_ref(),
            &spec.sources,
        )
        .await,
    );
    Ok(with_warnings(resp, warnings))
}
