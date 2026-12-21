//! Reaping a long-named server's objects left under their pre-#887 names.
//!
//! An instance of 55 to 63 characters had a `<instance>-kopia-ui` Deployment
//! and ConfigMap (valid names) but never a Service (an invalid one), so the
//! Deployment could be running with nothing in front of it. Those names are now
//! bounded ([`super::layout::server_child_name`]); the old objects are deleted
//! here, best-effort, and ONLY when they belong to this repository.

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{ConfigMap, Secret, Service};
use kube::Api;
use kube::core::ObjectMeta;

use super::layout::legacy_server_names;

/// Whether `meta` is an object THIS repository's server made: it carries an
/// owner reference with `owner_uid` (a namespaced `Repository`), or the
/// `ClusterRepository` back-reference UID label equal to it (a cluster-scoped
/// owner cannot be an owner reference). An empty `owner_uid` owns nothing.
/// **Pure.**
pub fn owned_by_instance(meta: &ObjectMeta, owner_uid: &str) -> bool {
    if owner_uid.is_empty() {
        return false;
    }
    let by_ref = meta
        .owner_references
        .as_ref()
        .is_some_and(|refs| refs.iter().any(|r| r.uid == owner_uid));
    let by_label = meta
        .labels
        .as_ref()
        .and_then(|l| l.get(crate::consts::CLUSTER_REPOSITORY_UID_LABEL))
        .is_some_and(|uid| uid == owner_uid);
    by_ref || by_label
}

/// Delete `name` through `api` if it exists and [`owned_by_instance`]. Returns
/// whether it deleted something; a foreign object of that name is left alone.
async fn reap_one<K>(api: &Api<K>, name: &str, owner_uid: &str) -> crate::error::Result<bool>
where
    K: kube::Resource + Clone + serde::de::DeserializeOwned + std::fmt::Debug,
{
    let Some(obj) = api.get_opt(name).await? else {
        return Ok(false);
    };
    if !owned_by_instance(obj.meta(), owner_uid) {
        return Ok(false);
    }
    crate::io::delete_exact(api, obj.meta()).await?;
    Ok(true)
}

/// Reap `instance`'s pre-#887 server objects in `namespace`: the Deployment,
/// ConfigMap and (never-valid, deleted for completeness) Service, the generated
/// password Secret and the credential mirrors. A no-op for every instance whose
/// names did not change ([`legacy_server_names`] is `None`).
///
/// BEST-EFFORT: a failure is logged and the reconcile carries on — the current
/// objects are already applied, and a leftover is retried on the next pass.
pub async fn reap_legacy_server_objects(
    client: &kube::Client,
    namespace: &str,
    instance: &str,
    owner_uid: &str,
) {
    let Some(legacy) = legacy_server_names(instance) else {
        return;
    };
    let results = [
        reap_one(
            &Api::<Deployment>::namespaced(client.clone(), namespace),
            &legacy.object,
            owner_uid,
        )
        .await,
        reap_one(
            &Api::<Service>::namespaced(client.clone(), namespace),
            &legacy.object,
            owner_uid,
        )
        .await,
        reap_one(
            &Api::<ConfigMap>::namespaced(client.clone(), namespace),
            &legacy.object,
            owner_uid,
        )
        .await,
    ];
    let secrets: Api<Secret> = Api::namespaced(client.clone(), namespace);
    let mut secret_results = Vec::new();
    for name in std::iter::once(&legacy.generated_secret).chain(&legacy.mirrored_creds) {
        secret_results.push((name.clone(), reap_one(&secrets, name, owner_uid).await));
    }
    let outcomes = results
        .into_iter()
        .map(|r| (legacy.object.clone(), r))
        .chain(secret_results);
    for (name, outcome) in outcomes {
        match outcome {
            Ok(true) => tracing::info!(
                %namespace, %instance, object = %name,
                "reaped a kopia web-UI server object left under its pre-#887 name"
            ),
            Ok(false) => {}
            Err(e) => tracing::warn!(
                %namespace, %instance, object = %name, error = %e,
                "could not reap a kopia web-UI server object left under its pre-#887 name; \
                 will retry on the next reconcile"
            ),
        }
    }
}
