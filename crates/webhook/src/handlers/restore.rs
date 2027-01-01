//! `Restore` admission: tenancy and `fromPolicy` repository selection.

use kopiur_api as api;

use api::restore::RestoreSpec;

use super::decode::{decode_object_spec, decode_old_spec, object_namespace, raw_object};
use super::response::with_warnings;
use super::server_access::refuse_foreign_repository;
use super::tenancy_gate::{DenialPrefix, apply_tenancy, tenancy_for};
use crate::error::{AdmissionError, AdmissionResult};
use crate::referent::{self, Referent, missing_referent_warning};
use kube::Api;
use kube::Client;
use kube::core::DynamicObject;
use kube::core::admission::{AdmissionRequest, AdmissionResponse, Operation};

// --- Restore ----------------------------------------------------------------

pub(super) async fn handle_restore(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: RestoreSpec = decode_object_spec(obj, "Restore")?;

    let mut errs = api::validate::validate_restore_spec(&spec);
    errs.extend(api::validate::validate_cache_legacy_budgets_for(
        &spec,
        decode_old_spec::<RestoreSpec>(req).as_ref(),
    ));
    if !errs.is_empty() {
        return Err(AdmissionError::Invalid(errs));
    }

    let mut warnings: Vec<String> = Vec::new();
    if let Some(repo) = &spec.repository {
        apply_tenancy(
            tenancy_for(repo, req.namespace.as_deref(), client).await,
            repo,
            "spec.repository",
            DenialPrefix::Bare,
            &mut warnings,
        )?;
        let namespace = req.namespace.as_deref();
        refuse_foreign_repository(req, repo, namespace, namespace, client).await?;
    }

    // `fromPolicy` repository selection (#368): decided by the shared
    // `select_restore_repository` kernel — the resolver backstop uses the same
    // function, so the webhook and the controller can never disagree. Refuses:
    // a multi-repository policy with no `spec.repository` selection (the N
    // members are independent captures; repository #1 is never guessed), and
    // an explicit `spec.repository` that is not a member of the policy's set
    // (a typo must not silently read a repository the recipe never wrote to —
    // this check applies to the single-repo shape too). Best-effort referent
    // read: no client or an unreadable/absent policy degrades to admit (the
    // controller's resolver is the backstop), same posture as the Snapshot
    // referent checks above.
    if req.operation == Operation::Create
        && let api::restore::RestoreSource::FromPolicy(fp) = &spec.source
        && let Some(client) = client
    {
        let restore_ns = object_namespace(req, obj);
        let policy_ns = fp.namespace.as_deref().unwrap_or(restore_ns);
        let policies: Api<kopiur_api::SnapshotPolicy> = Api::namespaced(client.clone(), policy_ns);
        let policy = referent::fetch(&policies, &fp.name).await;
        if policy.is_missing() {
            warnings.push(missing_referent_warning(
                "spec.source.fromPolicy",
                &format!("SnapshotPolicy \"{policy_ns}/{}\"", fp.name),
            ));
        }
        if let Referent::Found(policy) = policy {
            let selected = api::snapshot_policy::select_restore_repository(
                &policy.spec,
                &fp.name,
                policy_ns,
                spec.repository.as_ref(),
                restore_ns,
            )
            .map_err(|e| AdmissionError::Invalid(vec![e]))?;
            // An explicit `spec.repository` was asked above.
            if spec.repository.is_none() {
                refuse_foreign_repository(
                    req,
                    &selected,
                    Some(policy_ns),
                    Some(restore_ns),
                    Some(client),
                )
                .await?;
            }
        }
    }

    // Best-effort, non-blocking restore-direction securityContext warning.
    let target_pvc = match &spec.target {
        api::restore::RestoreTarget::PvcRef(r) => Some(r.name.as_str()),
        api::restore::RestoreTarget::Pvc(t) => Some(t.name.as_str()),
        // Neither writes a PVC, so there is no destination ownership to warn about.
        api::restore::RestoreTarget::Populator(_) | api::restore::RestoreTarget::StreamExec(_) => {
            None
        }
    };
    warnings.extend(
        spec.mover
            .as_ref()
            .and_then(|m| m.privileged_mode_warning(api::common::MoverOperation::Restore)),
    );
    warnings.extend(
        crate::secctx::restore_warnings(
            client,
            req.namespace.as_deref(),
            spec.mover.as_ref(),
            target_pvc,
        )
        .await,
    );
    // No Job-name-length warning here (#887): the controller derives a
    // bounded (≤ 57-character) mover Job name from any Restore name.
    Ok(with_warnings(resp, warnings))
}
