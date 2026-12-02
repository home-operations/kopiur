//! The backend's `tls.caBundleRef`: resolving the PEM bundle a mover trusts.

use super::*;

use kopiur_api::backend::Backend;

/// Default key within a `tls.caBundleRef` ConfigMap when unset — re-exported
/// from [`kopiur_api::consts`] (shared with the kubectl-plugin's client-side
/// resolver, which must agree on the default).
pub use kopiur_api::consts::DEFAULT_CA_BUNDLE_KEY;

/// Upper bound on a resolved CA bundle. The whole work spec must fit in a Job
/// env var ([`kopiur_mover::jobs`] caps it at 100 KiB against `MAX_ARG_STRLEN`),
/// so an oversized bundle is rejected HERE with a message naming the ConfigMap,
/// not later as an opaque work-spec-too-large build failure.
pub const MAX_CA_BUNDLE_BYTES: usize = 64 * 1024;

/// Resolve the PEM content of a backend's `tls.caBundleRef` ConfigMap, or
/// `Ok(None)` when the backend declares none.
///
/// **Namespace rule** (mirrors the `SecretKeyRef` convention documented on
/// [`kopiur_api::common::SecretKeyRef`]): `ConfigMapKeyRef` carries no
/// namespace, so a namespaced `Repository`'s bundle lives in the repository's
/// own namespace (`referrer_ns`), and a `ClusterRepository`'s in the operator's
/// namespace (`operator_ns`, from `KOPIUR_NAMESPACE`). The content — never a
/// reference — is inlined into the mover work spec, so the bundle does NOT need
/// to exist in every namespace movers run in.
///
/// Every failure is typed and actionable (what failed / why / how to fix), and
/// fails the reconcile BEFORE a Job is stamped — the alternative (a ConfigMap
/// volume with `optional: false`) leaves the pod wedged in
/// `ContainerCreating` with no condition and no event.
pub async fn resolve_backend_ca(
    client: &kube::Client,
    backend: &Backend,
    referrer_ns: Option<&str>,
    operator_ns: Option<&str>,
) -> Result<Option<String>> {
    use k8s_openapi::api::core::v1::ConfigMap;
    let Some(key_ref) = kopiur_mover::repo_meta::backend_tls_ca_keyref(backend) else {
        return Ok(None);
    };
    // An empty `caBundleRef: {}` is webhook-rejected (`validate_backend`), but
    // this runs defensively on possibly-pre-webhook objects: surface it, don't
    // silently skip TLS trust the user asked for.
    let Some(cm_name) = key_ref.config_map_name.as_deref() else {
        return Err(Error::Validation(
            "tls.caBundleRef is set but names no ConfigMap. Fix: set \
             tls.caBundleRef.configMapName, or remove the caBundleRef block"
                .to_string(),
        ));
    };
    let ns = match referrer_ns.or(operator_ns) {
        Some(ns) => ns.to_string(),
        None => {
            return Err(Error::Invariant(format!(
                "cannot find tls.caBundleRef ConfigMap {cm_name:?}: a \
                 ClusterRepository's CA bundle lives in the operator's namespace, \
                 but KOPIUR_NAMESPACE is unset. Fix: set KOPIUR_NAMESPACE, or use a \
                 namespaced Repository"
            )));
        }
    };
    let key = key_ref.key.as_deref().unwrap_or(DEFAULT_CA_BUNDLE_KEY);
    let api: Api<ConfigMap> = Api::namespaced(client.clone(), &ns);
    let cm = api.get_opt(cm_name).await?.ok_or_else(|| {
        Error::MissingCaBundle(format!(
            "tls.caBundleRef ConfigMap {ns}/{cm_name} not found. Fix: create it with \
             the PEM CA bundle under key {key:?}"
        ))
    })?;
    // ConfigMaps carry text under `data` and bytes under `binaryData`; a PEM
    // bundle is text, but accept both so `kubectl create configmap --from-file`
    // works however the file was attached.
    let content = cm
        .data
        .as_ref()
        .and_then(|d| d.get(key))
        .cloned()
        .or_else(|| {
            cm.binary_data
                .as_ref()
                .and_then(|d| d.get(key))
                .and_then(|b| String::from_utf8(b.0.clone()).ok())
        });
    let Some(pem) = content else {
        let available: Vec<_> = cm
            .data
            .iter()
            .flat_map(|d| d.keys())
            .chain(cm.binary_data.iter().flat_map(|d| d.keys()))
            .cloned()
            .collect();
        return Err(Error::MissingCaBundle(format!(
            "tls.caBundleRef ConfigMap {ns}/{cm_name} has no key {key:?} (found: \
             {available:?}). Fix: add the PEM CA bundle under that key, or set \
             tls.caBundleRef.key"
        )));
    };
    if !pem.contains("BEGIN CERTIFICATE") {
        return Err(Error::Validation(format!(
            "tls.caBundleRef ConfigMap {ns}/{cm_name} key {key:?} is not a PEM \
             certificate bundle (no \"BEGIN CERTIFICATE\" block). Fix: store the CA \
             chain PEM-encoded"
        )));
    }
    if pem.len() > MAX_CA_BUNDLE_BYTES {
        return Err(Error::Validation(format!(
            "tls.caBundleRef ConfigMap {ns}/{cm_name} key {key:?} is {} bytes, \
             over the {MAX_CA_BUNDLE_BYTES}-byte limit. Fix: keep only the CA chain \
             this endpoint needs",
            pem.len()
        )));
    }
    Ok(Some(pem))
}
