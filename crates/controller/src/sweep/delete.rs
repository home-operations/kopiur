//! The guarded delete every Secret/ConfigMap victim goes through: pinned to
//! the classified `uid` + `resourceVersion` (the TOCTOU guard).

use kube::api::{DeleteParams, Preconditions};
use kube::{Api, Resource};

use crate::error::Result;

/// What one guarded delete did (see [`delete_with_preconditions`]).
pub(crate) enum DeleteOutcome {
    /// The object was deleted.
    Deleted,
    /// 404 (already gone) or 409 (changed since classification — a live run
    /// reclaimed it): spared, re-evaluated next pass.
    Spared,
    /// 403: the operator lacks the delete verb for this resource.
    Forbidden,
}

/// Delete `name` pinned to the exact `uid`+`resourceVersion` the sweep
/// classified, tolerating the benign outcomes (module doc: the TOCTOU guard).
pub(crate) async fn delete_with_preconditions<K>(
    api: &Api<K>,
    name: &str,
    uid: Option<String>,
    resource_version: Option<String>,
) -> Result<DeleteOutcome>
where
    K: Resource + Clone + serde::de::DeserializeOwned + std::fmt::Debug,
{
    let dp = DeleteParams {
        preconditions: Some(Preconditions {
            uid,
            resource_version,
        }),
        ..DeleteParams::default()
    };
    match api.delete(name, &dp).await {
        Ok(_) => Ok(DeleteOutcome::Deleted),
        Err(kube::Error::Api(ae)) if ae.code == 404 || ae.code == 409 => Ok(DeleteOutcome::Spared),
        Err(kube::Error::Api(ae)) if ae.code == 403 => Ok(DeleteOutcome::Forbidden),
        Err(e) => Err(crate::error::Error::Kube(e)),
    }
}
