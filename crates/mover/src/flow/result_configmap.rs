//! The run's result `ConfigMap`: how a mover hands the controller data that has to
//! outlive its Job.

use std::time::Duration;

use k8s_openapi::api::core::v1::ConfigMap;
use kopiur_mover::bootstrap::RESULT_CONFIGMAP_KEY;
use kopiur_mover::error::{MoverError, Result};
use kopiur_mover::status::kube_client;
use kube::api::{Patch, PatchParams};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tracing::warn;

/// The waits between the attempts of one request, for an API server that is briefly
/// away.
const RETRY_AFTER: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// A write that has to get through, or one that the next one makes up for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Write {
    /// Retried, for up to the sum of [`RETRY_AFTER`].
    Lasting,
    /// Tried once: another write follows that holds the same and more.
    Interim,
}

/// Merge-patch the result JSON into the ConfigMap's `data` (adds
/// [`RESULT_CONFIGMAP_KEY`] without disturbing the work-spec key).
pub(crate) async fn write_result_configmap(
    cm_name: &str,
    namespace: &str,
    result: &impl Serialize,
    write: Write,
) -> Result<()> {
    let api: kube::Api<ConfigMap> = kube::Api::namespaced(kube_client().await?, namespace);
    let body = serde_json::json!({
        "data": {
            RESULT_CONFIGMAP_KEY: serde_json::to_string(result)
                .map_err(|source| MoverError::ResultSerialize { source })?
        }
    });
    let waits: &[Duration] = match write {
        Write::Lasting => &RETRY_AFTER,
        Write::Interim => &[],
    };
    let params = PatchParams::apply("kopiur.home-operations.com/mover");
    let patch = Patch::Merge(&body);
    retrying(waits, async || api.patch(cm_name, &params, &patch).await)
        .await
        .map_err(|source| MoverError::ResultConfigMapPatch {
            configmap: cm_name.to_string(),
            namespace: namespace.to_string(),
            source: Box::new(source),
        })?;
    Ok(())
}

/// What an earlier attempt of the same Job left in its result `ConfigMap`. `None` only
/// when there is certainly nothing: whoever writes next replaces what is there, so
/// "could not read it" is an error.
pub(crate) async fn read_result_configmap<T: DeserializeOwned>(
    cm_name: &str,
    namespace: &str,
) -> Result<Option<T>> {
    let api = kube::Api::namespaced(kube_client().await?, namespace);
    read_result(&api, cm_name, namespace, &RETRY_AFTER).await
}

/// [`read_result_configmap`] over a given client and waits.
pub(crate) async fn read_result<T: DeserializeOwned>(
    api: &kube::Api<ConfigMap>,
    cm_name: &str,
    namespace: &str,
    waits: &[Duration],
) -> Result<Option<T>> {
    let failed =
        |source: Box<dyn std::error::Error + Send + Sync>| MoverError::ResultConfigMapRead {
            configmap: cm_name.to_string(),
            namespace: namespace.to_string(),
            source,
        };
    let found = retrying(waits, async || api.get_opt(cm_name).await)
        .await
        .map_err(|e| failed(e.into()))?;
    found
        .and_then(|cm| cm.data)
        .and_then(|mut data| data.remove(RESULT_CONFIGMAP_KEY))
        .map(|json| serde_json::from_str(&json))
        .transpose()
        .map_err(|e| failed(e.into()))
}

/// `request`, once more after each of `waits` until it succeeds.
async fn retrying<T>(
    waits: &[Duration],
    request: impl AsyncFn() -> kube::Result<T>,
) -> kube::Result<T> {
    for wait in waits {
        match request().await {
            Ok(value) => return Ok(value),
            Err(e) => {
                warn!(error = %e, retry_after = ?wait, "result ConfigMap request failed; retrying");
                tokio::time::sleep(*wait).await;
            }
        }
    }
    request().await
}
