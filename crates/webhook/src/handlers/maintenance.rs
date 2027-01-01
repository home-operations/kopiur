//! `Maintenance` admission, including the refusal of a repository behind a kopia
//! server and the verified-owner cache exemption for a
//! repository's projected `Maintenance`.

use kopiur_api as api;

use api::common::RepositoryKind;
use api::error::{ScheduleError, StorageOnlyConsumer};
use api::maintenance::MaintenanceSpec;

use super::decode::{decode_object_spec, decode_old_spec, raw_object};
use super::response::with_warnings;
use super::server_access::refuse_server_repositories;
use super::tenancy_gate::{DenialPrefix, apply_tenancy, tenancy_for};
use crate::error::{AdmissionError, AdmissionResult};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::Api;
use kube::Client;
use kube::core::DynamicObject;
use kube::core::admission::{AdmissionRequest, AdmissionResponse};

// --- Maintenance ------------------------------------------------------------

pub(super) async fn handle_maintenance(
    req: &AdmissionRequest<DynamicObject>,
    resp: AdmissionResponse,
    client: Option<&Client>,
) -> AdmissionResult {
    let obj = raw_object(req)?;
    let spec: MaintenanceSpec = decode_object_spec(obj, "Maintenance")?;

    let mut errs = api::validate::validate_maintenance(&spec);
    // Admission-only: the quick/full jitter windows, which the shared aggregate has
    // never validated at all — so PARSE and bound are both new rejections here.
    errs.extend(api::validate::validate_maintenance_admission_extras(&spec));
    // Skipped for a VERIFIED projection of a repository (#707/#714 review): the
    // controller-owner repository is fetched, its uid matched, and its own
    // `spec.maintenance.mover.cache` must equal this object's.
    let parent_cache = verified_parent_maintenance_cache(req, &obj.metadata, client).await;
    errs.extend(api::validate::validate_maintenance_cache_legacy_budgets(
        &spec,
        decode_old_spec::<MaintenanceSpec>(req).as_ref(),
        parent_cache.as_ref().map(Option::as_ref),
    ));
    if !errs.is_empty() {
        return Err(AdmissionError::Invalid(errs));
    }

    // The run-now annotations are user input too: refuse garbage at admission
    // (same shared parser the controller uses) so a typo'd timestamp can't
    // reach the reconciler. Objects annotated while the webhook was down are
    // still degraded gracefully controller-side.
    if let Err(message) = api::maintenance::parse_run_annotations(obj.metadata.annotations.as_ref())
    {
        return Err(AdmissionError::Invalid(vec![
            ScheduleError::InvalidRunAnnotation { message }.into(),
        ]));
    }

    let mut warnings = Vec::new();
    apply_tenancy(
        tenancy_for(&spec.repository, req.namespace.as_deref(), client).await,
        &spec.repository,
        "spec.repository",
        DenialPrefix::Bare,
        &mut warnings,
    )?;
    let reference = (StorageOnlyConsumer::Maintenance, &spec.repository);
    refuse_server_repositories(req, &[reference], client).await?;

    Ok(with_warnings(resp, warnings))
}

/// The `spec.maintenance.mover.cache` of the repository this `Maintenance` claims
/// as its controller owner — `Some` only when that repository exists and its uid
/// matches the owner reference, so a user-written owner reference alone proves
/// nothing (#714 review). `None` (no exemption, fail closed) without a client, on
/// any lookup error, or on a uid mismatch.
///
/// The owner is read through [`crate::referent::fetch`] like every other
/// point-read, but with the OPPOSITE polarity to a reference check: only a
/// verified [`crate::referent::Referent::Found`] grants the exemption; a
/// `Missing` owner and an `Unreadable` one both deny it.
pub(super) async fn verified_parent_maintenance_cache(
    req: &AdmissionRequest<DynamicObject>,
    meta: &ObjectMeta,
    client: Option<&Client>,
) -> Option<Option<api::common::CacheDefaults>> {
    let owner = api::validate::repository_controller_ref(
        meta.owner_references.as_deref().unwrap_or_default(),
    )?;
    let client = client?;
    let cache_of = |m: Option<api::maintenance::RepositoryMaintenanceSpec>| {
        m.and_then(|m| m.mover).and_then(|m| m.cache)
    };
    let (uid, cache) = match RepositoryKind::from_kind_str(&owner.kind)? {
        RepositoryKind::ClusterRepository => {
            let api: Api<api::ClusterRepository> = Api::all(client.clone());
            let r = verified_owner(crate::referent::fetch(&api, &owner.name).await)?;
            (r.metadata.uid, cache_of(r.spec.maintenance))
        }
        RepositoryKind::Repository => {
            let api = Api::<api::Repository>::namespaced(client.clone(), req.namespace.as_deref()?);
            let r = verified_owner(crate::referent::fetch(&api, &owner.name).await)?;
            (r.metadata.uid, cache_of(r.spec.maintenance))
        }
    };
    (uid.as_deref() == Some(owner.uid.as_str())).then_some(cache)
}

/// **Pure.** The owner repository for the managed-Maintenance cache exemption,
/// only when it was verifiably read. Exhaustive so a new [`crate::referent::Referent`]
/// state cannot silently grant the exemption: NotFound and any read error are
/// "no exemption" (fail closed), the opposite of a reference check's "admit on
/// NotFound".
pub(super) fn verified_owner<T>(read: crate::referent::Referent<T>) -> Option<T> {
    use crate::referent::Referent;
    match read {
        Referent::Found(owner) => Some(owner),
        Referent::Missing | Referent::Unreadable(_) => None,
    }
}
