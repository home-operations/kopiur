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
use crate::error::{Error, Result};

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

/// What a settled [`reap_one`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reaped {
    /// Nothing of ours under that name: absent, or someone else's.
    NothingOfOurs,
    /// Ours, and now deleted.
    Deleted,
}

/// Delete `name` through `api` if it exists and [`owned_by_instance`]; a
/// foreign object of that name is left alone. `Err` means this object is NOT
/// settled and must be tried again; a `403` comes back as an actionable
/// [`Error::MissingDependency`] naming the object and both ways out.
async fn reap_one<K>(api: &Api<K>, name: &str, instance: &str, owner_uid: &str) -> Result<Reaped>
where
    K: kube::Resource<DynamicType = ()> + Clone + serde::de::DeserializeOwned + std::fmt::Debug,
{
    let reaped = async {
        let Some(obj) = api.get_opt(name).await? else {
            return Ok(Reaped::NothingOfOurs);
        };
        if !owned_by_instance(obj.meta(), owner_uid) {
            return Ok(Reaped::NothingOfOurs);
        }
        crate::io::delete_exact(api, obj.meta()).await?;
        Ok(Reaped::Deleted)
    };
    match reaped.await {
        Ok(Reaped::Deleted) => {
            tracing::info!(
                object = %name,
                "reaped a kopia web-UI server object left under its pre-#887 name"
            );
            Ok(Reaped::Deleted)
        }
        Ok(Reaped::NothingOfOurs) => Ok(Reaped::NothingOfOurs),
        Err(e) => {
            let e = legacy_reap_error(
                e,
                &K::kind(&()),
                api.namespace().unwrap_or(""),
                name,
                instance,
            );
            tracing::warn!(
                object = %name, error = %e,
                "could not reap a kopia web-UI server object left under its pre-#887 name; \
                 will retry on the next reconcile"
            );
            Err(e)
        }
    }
}

/// Map a failed legacy reap of `kind` `namespace/name` to an actionable error.
/// **Pure.** A `403` says what is left behind and why it matters (a running
/// Deployment, or a Secret that is a copy of the repository password), and
/// gives both fixes: grant the delete, or delete it by hand. Anything else
/// (an outage, a timeout) passes through and is simply retried.
pub(super) fn legacy_reap_error(
    e: Error,
    kind: &str,
    namespace: &str,
    name: &str,
    instance: &str,
) -> Error {
    if e.api_code() != Some(403) {
        return e;
    }
    Error::MissingDependency(format!(
        "the operator may not delete {kind} `{namespace}/{name}` (HTTP 403), which kopiur 0.11.6 \
         or earlier created for repository `{instance}`'s web-UI server under a name that is no \
         longer used. It is left behind until this succeeds: a Deployment keeps running, and a \
         Secret keeps a copy of the repository's credentials. Fix: set `{flag}: true` in the \
         Helm chart so the operator may delete it, or delete it yourself with `kubectl delete \
         {resource} {name} -n {namespace}`",
        flag = crate::consts::KOPIA_UI_FLAG,
        resource = kind.to_lowercase(),
    ))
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

/// What one legacy sweep did and what it could not do.
#[derive(Debug, Default)]
pub struct LegacyReap {
    /// The pre-#887 generated-password Secret that was deleted, if one was.
    /// The server now reads a NEW generated password from the Secret under
    /// the current name, so whoever logged in with the old one must re-read it.
    pub rotated_password_from: Option<String>,
    /// The first object that could not be settled, if any. While this is
    /// `Some` the sweep is NOT done: an unreaped Deployment keeps running and
    /// an unreaped mirror Secret is a copy of the repository's credentials.
    pub unsettled: Option<Error>,
}

/// Reap `instance`'s pre-#887 server objects in `namespace`: the Deployment,
/// ConfigMap and (never-valid, deleted for completeness) Service, the generated
/// password Secret and the credential mirrors.
///
/// Costs nothing in the steady state: a no-op for every instance whose names
/// did not change ([`legacy_server_names`] is `None`), and for one this process
/// already swept to completion (`confirmed_reaped`).
///
/// [`LegacyReap::unsettled`] is set until EVERY object is settled (#887 final
/// review): the sweep is not recorded, every object is still attempted, and
/// the first failure is handed back so the caller keeps retrying instead of
/// declaring the teardown done.
#[tracing::instrument(skip(client, owner_uid))]
pub async fn reap_legacy_server_objects(
    client: &kube::Client,
    namespace: &str,
    instance: &str,
    owner_uid: &str,
) -> LegacyReap {
    let Some(legacy) = legacy_server_names(instance) else {
        return LegacyReap::default();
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
        return LegacyReap::default();
    }
    let object = legacy.object.as_str();
    let secrets: Api<Secret> = Api::namespaced(client.clone(), namespace);
    let mut first_error = None;
    let mut settle = |outcome: Result<Reaped>| match outcome {
        Ok(reaped) => Some(reaped),
        Err(e) => {
            first_error.get_or_insert(e);
            None
        }
    };
    settle(
        reap_one(
            &Api::<Deployment>::namespaced(client.clone(), namespace),
            object,
            instance,
            owner_uid,
        )
        .await,
    );
    settle(
        reap_one(
            &Api::<Service>::namespaced(client.clone(), namespace),
            object,
            instance,
            owner_uid,
        )
        .await,
    );
    settle(
        reap_one(
            &Api::<ConfigMap>::namespaced(client.clone(), namespace),
            object,
            instance,
            owner_uid,
        )
        .await,
    );
    let generated = settle(reap_one(&secrets, &legacy.generated_secret, instance, owner_uid).await);
    for name in &legacy.mirrored_creds {
        settle(reap_one(&secrets, name, instance, owner_uid).await);
    }
    if first_error.is_none()
        && let Ok(mut done) = confirmed_reaped().lock()
    {
        done.insert(key);
    }
    LegacyReap {
        rotated_password_from: (generated == Some(Reaped::Deleted))
            .then(|| legacy.generated_secret.clone()),
        unsettled: first_error,
    }
}
