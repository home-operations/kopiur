//! The CA bundle a session pod trusts, and the operator namespace it is read
//! from (known by the caller, or discovered fail-closed).

use kopiur_api::consts::DEFAULT_CA_BUNDLE_KEY;
use kube::Api;

use super::RepoHandle;
use crate::ctx::OpsCtx;
use crate::error::{OpsError, classify_kube};

/// Where a `ClusterRepository`'s `tls.caBundleRef` ConfigMap lives — the
/// operator's own namespace. Exhaustive: a caller either knows it (a server
/// reads `KOPIUR_NAMESPACE` from its own pod) or asks for the CLI's discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperatorNamespace {
    /// The namespace, already known to the caller.
    Known(String),
    /// Discover it from the single controller Deployment cluster-wide.
    DiscoverFromControllerDeployment,
}

/// **Pure.** The operator namespace when the caller already knows it, or `None`
/// when the cluster must be asked. Split out of [`resolve_ca_bundle`] so the
/// "does this bypass the cluster lookup?" decision is exhaustive over
/// [`OperatorNamespace`] and directly testable.
pub fn known_operator_namespace(source: &OperatorNamespace) -> Option<&str> {
    match source {
        OperatorNamespace::Known(ns) => Some(ns.as_str()),
        OperatorNamespace::DiscoverFromControllerDeployment => None,
    }
}

/// Resolve the PEM content of the repository backend's `tls.caBundleRef`
/// ConfigMap, or `Ok(None)` when the backend declares none — the client-side
/// twin of the controller's `resolve_backend_ca`, with the same namespace rule:
/// a namespaced `Repository`'s bundle lives in the repository's own namespace,
/// a `ClusterRepository`'s in the operator's. A caller that does not know the
/// operator's namespace passes
/// [`OperatorNamespace::DiscoverFromControllerDeployment`], which finds it the
/// same way the mover-image lookup finds the operator: exactly one controller
/// Deployment cluster-wide (fail closed on zero or several — see
/// [`crate::browse::session::CONTROLLER_DEPLOYMENT_SELECTOR`]).
pub async fn resolve_ca_bundle(
    ctx: &OpsCtx,
    repo: &RepoHandle,
    operator_ns: &OperatorNamespace,
) -> Result<Option<String>, OpsError> {
    use k8s_openapi::api::core::v1::ConfigMap;
    let Some(key_ref) = kopiur_mover::repo_meta::backend_tls_ca_keyref(&repo.backend) else {
        return Ok(None);
    };
    let Some(cm_name) = key_ref.config_map_name.as_deref() else {
        // Webhook-rejected normally; surface it rather than silently skipping
        // TLS trust the repository asked for.
        return Err(OpsError::CaBundleUnresolvable {
            repository: repo.name.clone(),
            detail: "tls.caBundleRef is set but names no ConfigMap".to_string(),
            fix: "set tls.caBundleRef.configMapName, or remove caBundleRef".to_string(),
        });
    };
    let ns = match &repo.namespace {
        Some(ns) => ns.clone(),
        None => match known_operator_namespace(operator_ns) {
            Some(ns) => ns.to_string(),
            None => {
                discover_operator_namespace(
                    ctx,
                    &repo.name,
                    &format!("its tls.caBundleRef ConfigMap {cm_name:?}"),
                )
                .await?
            }
        },
    };
    let key = key_ref.key.as_deref().unwrap_or(DEFAULT_CA_BUNDLE_KEY);
    let api: Api<ConfigMap> = Api::namespaced(ctx.client.clone(), &ns);
    let cm = api
        .get_opt(cm_name)
        .await
        .map_err(|e| {
            classify_kube(
                "get",
                "ConfigMap",
                "configmaps",
                Some(&ns),
                Some(cm_name),
                e,
            )
        })?
        .ok_or_else(|| OpsError::CaBundleUnresolvable {
            repository: repo.name.clone(),
            detail: format!("ConfigMap {ns}/{cm_name} not found"),
            fix: format!("create it with the PEM CA bundle under key {key:?}"),
        })?;
    // Text under `data`, bytes under `binaryData` — accept both, like the
    // controller, so `kubectl create configmap --from-file` works either way.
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
        return Err(OpsError::CaBundleUnresolvable {
            repository: repo.name.clone(),
            detail: format!("ConfigMap {ns}/{cm_name} has no key {key:?} (found: {available:?})"),
            fix: "add the PEM CA bundle under that key, or set tls.caBundleRef.key to an \
                  existing key"
                .to_string(),
        });
    };
    if !pem.contains("BEGIN CERTIFICATE") {
        return Err(OpsError::CaBundleUnresolvable {
            repository: repo.name.clone(),
            detail: format!(
                "ConfigMap {ns}/{cm_name} key {key:?} is not a PEM certificate bundle \
                 (no \"BEGIN CERTIFICATE\" block)"
            ),
            fix: "store the CA chain PEM-encoded".to_string(),
        });
    }
    Ok(Some(pem))
}

/// Discover the operator's namespace (where a `ClusterRepository`'s
/// `tls.caBundleRef` ConfigMap lives, and where a Central repository's browse
/// sessions run) from the single controller Deployment — the same
/// exactly-one-cluster-wide convention `resolve_mover_image` uses, so a
/// spoofed kopiur-labeled Deployment cannot silently redirect the lookup.
/// `needed_for` says, in the error, what the repository needs it for.
pub(super) async fn discover_operator_namespace(
    ctx: &OpsCtx,
    repository: &str,
    needed_for: &str,
) -> Result<String, OpsError> {
    use k8s_openapi::api::apps::v1::Deployment;
    let selector = crate::browse::session::CONTROLLER_DEPLOYMENT_SELECTOR;
    let api: Api<Deployment> = Api::all(ctx.client.clone());
    let list = api
        .list(&kube::api::ListParams::default().labels(selector))
        .await
        .map_err(|e| classify_kube("list", "Deployment", "deployments", None, None, e))?;
    match list.items.as_slice() {
        [] => Err(OpsError::OperatorNamespaceUnresolvable {
            repository: repository.to_string(),
            needed_for: needed_for.to_string(),
            why: format!("no Deployment matches {selector} in any namespace"),
            fix: "check that the kopiur operator is installed".to_string(),
        }),
        [only] => {
            only.metadata
                .namespace
                .clone()
                .ok_or_else(|| OpsError::OperatorNamespaceUnresolvable {
                    repository: repository.to_string(),
                    needed_for: needed_for.to_string(),
                    why: "the controller Deployment carries no namespace".to_string(),
                    fix: "check the install; a namespaced Deployment always has one".to_string(),
                })
        }
        many => Err(OpsError::OperatorNamespaceUnresolvable {
            repository: repository.to_string(),
            needed_for: needed_for.to_string(),
            why: format!(
                "{} Deployments match {selector}: {}, so the operator namespace is ambiguous",
                many.len(),
                many.iter()
                    .map(|d| format!(
                        "{}/{}",
                        d.metadata.namespace.clone().unwrap_or_default(),
                        d.metadata.name.clone().unwrap_or_default()
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            fix: "remove the extra or stale controller Deployment (there should be only one)"
                .to_string(),
        }),
    }
}
