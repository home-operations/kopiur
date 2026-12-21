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

/// Delete `name` through `api` if it exists and [`owned_by_instance`]; a
/// foreign object of that name is left alone. Best-effort: the outcome is
/// logged, and the return says only whether this object is SETTLED (gone, not
/// ours, or just deleted) — `false` means it must be tried again.
async fn reap_one<K>(api: &Api<K>, name: &str, owner_uid: &str) -> bool
where
    K: kube::Resource + Clone + serde::de::DeserializeOwned + std::fmt::Debug,
{
    let reaped = async {
        let Some(obj) = api.get_opt(name).await? else {
            return Ok(false);
        };
        if !owned_by_instance(obj.meta(), owner_uid) {
            return Ok(false);
        }
        crate::io::delete_exact(api, obj.meta())
            .await
            .map(|()| true)
    };
    match reaped.await {
        Ok(deleted) => {
            if deleted {
                tracing::info!(
                    object = %name,
                    "reaped a kopia web-UI server object left under its pre-#887 name"
                );
            }
            true
        }
        Err(e) => {
            tracing::warn!(
                object = %name, error = %e,
                "could not reap a kopia web-UI server object left under its pre-#887 name; \
                 will retry on the next reconcile"
            );
            false
        }
    }
}

/// The `(namespace, instance, owner UID)` servers whose legacy objects this
/// process has CONFIRMED gone. Nothing ever creates a pre-#887 name again, so
/// once a sweep settles every object there is nothing left to look for: later
/// reconciles skip the GETs entirely. In memory on purpose — a restart or a
/// new leader sweeps once more (a handful of 404s) and settles again; no
/// persistent state is needed for something that is cleanup, not correctness.
fn confirmed_reaped() -> &'static SettledServers {
    static SETTLED: std::sync::OnceLock<SettledServers> = std::sync::OnceLock::new();
    SETTLED.get_or_init(Default::default)
}

/// `(namespace, instance, owner UID)` of every server [`confirmed_reaped`]
/// has recorded.
type SettledServers = std::sync::Mutex<std::collections::HashSet<(String, String, String)>>;

/// Reap `instance`'s pre-#887 server objects in `namespace`: the Deployment,
/// ConfigMap and (never-valid, deleted for completeness) Service, the generated
/// password Secret and the credential mirrors.
///
/// Costs nothing in the steady state: a no-op for every instance whose names
/// did not change ([`legacy_server_names`] is `None`), and for one this process
/// already swept to completion (`confirmed_reaped`). A sweep with any failed
/// object is NOT recorded, so it is retried on the next reconcile. Best-effort.
#[tracing::instrument(skip(client, owner_uid))]
pub async fn reap_legacy_server_objects(
    client: &kube::Client,
    namespace: &str,
    instance: &str,
    owner_uid: &str,
) {
    let Some(legacy) = legacy_server_names(instance) else {
        return;
    };
    let key = (
        namespace.to_string(),
        instance.to_string(),
        owner_uid.to_string(),
    );
    if confirmed_reaped()
        .lock()
        .is_ok_and(|settled| settled.contains(&key))
    {
        return;
    }
    let object = legacy.object.as_str();
    let secrets: Api<Secret> = Api::namespaced(client.clone(), namespace);
    let mut settled = true;
    settled &= reap_one(
        &Api::<Deployment>::namespaced(client.clone(), namespace),
        object,
        owner_uid,
    )
    .await;
    settled &= reap_one(
        &Api::<Service>::namespaced(client.clone(), namespace),
        object,
        owner_uid,
    )
    .await;
    settled &= reap_one(
        &Api::<ConfigMap>::namespaced(client.clone(), namespace),
        object,
        owner_uid,
    )
    .await;
    for name in std::iter::once(&legacy.generated_secret).chain(&legacy.mirrored_creds) {
        settled &= reap_one(&secrets, name, owner_uid).await;
    }
    if settled && let Ok(mut done) = confirmed_reaped().lock() {
        done.insert(key);
    }
}
