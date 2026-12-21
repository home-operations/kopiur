//! A `status.conditions` write for a writer that is NOT the first in its
//! reconcile, or that shares the array with another process (a mover).

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::api::{Patch, PatchParams};
use kube::{Api, Resource, ResourceExt};
use serde::de::DeserializeOwned;

use super::FIELD_MANAGER;
use crate::error::{Error, Result};

/// How many times a guarded write re-reads after losing a race before the
/// conflict is returned (transient: the reconcile retries).
const GUARDED_WRITE_ATTEMPTS: usize = 3;

/// Rewrite `name`'s `status.conditions` from the LIVE array, under a
/// `metadata.resourceVersion` precondition. Returns whether a patch was sent.
///
/// A `status.conditions` patch REPLACES the whole array. A writer that is not
/// the first in its reconcile, or that shares the array with a mover (the
/// verify mover upserts `Verified`), therefore must:
///
/// 1. build on the array as it is NOW, never on the reconcile-start copy —
///    that copy lacks whatever this pass's main patch just wrote;
/// 2. write only if nobody changed the object since that read — otherwise a
///    condition another writer upserted in between is erased.
///
/// So this GETs the object, hands its conditions to `build`, and PATCHes the
/// returned array with the read's `resourceVersion`; a `409` (someone wrote in
/// between) re-reads and rebuilds, up to [`GUARDED_WRITE_ATTEMPTS`] times. It
/// is the controller-side twin of the mover's read-modify-write
/// (`kopiur_mover::status::conditions_merge`).
///
/// Nothing is written when the object is gone or when `build` returns `None`
/// (no transition on the live array). **A failed re-read is an error, never a
/// fallback to the caller's stale copy** (#892 final review): patching from
/// that copy is exactly the clobber this function exists to prevent, and the
/// reconcile's retry is cheap.
pub async fn rewrite_live_conditions<K, F>(api: &Api<K>, name: &str, build: F) -> Result<bool>
where
    K: Clone + serde::Serialize + DeserializeOwned + std::fmt::Debug + Resource,
    F: Fn(&[Condition]) -> Option<Vec<Condition>>,
{
    let pp = PatchParams::apply(FIELD_MANAGER);
    let mut conflict = None;
    for _ in 0..GUARDED_WRITE_ATTEMPTS {
        let Some(live) = api.get_opt(name).await? else {
            return Ok(false);
        };
        let status = serde_json::to_value(&live)?.get("status").cloned();
        let Some(conditions) = build(&super::conditions_from_status(status.as_ref())) else {
            return Ok(false);
        };
        let body = serde_json::json!({
            "metadata": { "resourceVersion": live.resource_version() },
            "status": { "conditions": conditions },
        });
        match api.patch_status(name, &pp, &Patch::Merge(&body)).await {
            Ok(_) => return Ok(true),
            Err(kube::Error::Api(status)) if status.code == 409 => {
                tracing::debug!(%name, "conditions: lost a write race; re-reading");
                conflict = Some(kube::Error::Api(status));
            }
            Err(e) => return Err(Error::Kube(e)),
        }
    }
    Err(conflict.map_or_else(
        || Error::Invariant("a guarded conditions write made no attempt".into()),
        Error::Kube,
    ))
}
