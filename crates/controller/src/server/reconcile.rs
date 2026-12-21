//! The IO side: [`reconcile_server`] (ensure or tear down per [`ServerAction`]),
//! the status pin it produces, and the mirrored-credentials cleanup.

use std::collections::BTreeMap;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;

use super::ensure::ensure_in;
use super::layout::generated_secret_name;
use super::layout::server_object_name;
use super::plan::plan_server;
use super::plan::{ServerAction, mirrored_creds_secret_name};

/// The status block the reconciler pins after a successful ensure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerStatusPin {
    /// In-cluster endpoint (`<service>.<namespace>.svc:<port>`).
    pub endpoint: String,
    /// Namespace the server objects were applied to (pinned for migration detection).
    pub namespace: String,
    /// Resolved auth-mode discriminant (`Generate`/`SecretRef`/`Insecure`).
    pub auth_mode: String,
    /// Effective read-only state of the served connection (`spec.mode: ReadOnly` OR
    /// `spec.server.readOnly`). Pinned to `status.server.readOnly`.
    pub read_only: bool,
    /// For `Generate` mode: the operator-owned credentials Secret name.
    pub generated_secret_ref: Option<String>,
}

/// Outcome of [`reconcile_server`]: pin status, clear it, or nothing to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerOutcome {
    /// A server was applied/migrated; pin the given status.
    Active(ServerStatusPin),
    /// The server was torn down; clear `status.server`.
    Cleared,
    /// The server's current objects were deleted, but objects it left under
    /// pre-#887 names could not be ([`ServerReconciled::legacy`] says why).
    /// `status.server` is KEPT, so the next reconcile plans the teardown again
    /// and retries, instead of forgetting a running Deployment and a copy of
    /// the repository's credentials.
    TeardownIncomplete,
    /// Nothing to do (no server desired, none observed).
    Noop,
}

/// What [`reconcile_server`] did: the status outcome, and the legacy sweep
/// that ran with it.
#[derive(Debug)]
pub struct ServerReconciled {
    /// What to do with `status.server`.
    pub outcome: ServerOutcome,
    /// The sweep of objects left under pre-#887 names.
    pub legacy: super::legacy::LegacyReap,
}

impl ServerReconciled {
    fn plain(outcome: ServerOutcome) -> Self {
        Self {
            outcome,
            legacy: Default::default(),
        }
    }
}

/// Everything the orchestration needs, computed by each reconciler (which differ on
/// ownership/cleanup but share the build+apply core).
pub struct ServerReconcileCtx<'a> {
    /// The kube client for the apply/delete IO.
    pub client: &'a kube::Client,
    /// Owning repository name (drives object names + the instance label).
    pub instance: &'a str,
    /// The repository's storage backend (filesystem → repo volume mount).
    pub backend: &'a kopiur_api::backend::Backend,
    /// The repository's encryption config (names the credentials Secret).
    pub encryption: &'a kopiur_api::common::Encryption,
    /// The (namespace-agnostic) server spec; `None` when disabled.
    pub server: Option<&'a kopiur_api::server::ServerSpec>,
    /// Whether the repository's `spec.mode` forbids writes (`ReadOnly`). A ReadOnly repo
    /// forces the server's connection read-only regardless of `spec.server.readOnly`.
    pub read_only_mode: bool,
    /// Target namespace when enabled.
    pub target_namespace: Option<String>,
    /// `status.server.namespace` (the last-applied namespace).
    pub observed_namespace: Option<String>,
    /// Owner reference for children (namespaced `Repository` only).
    pub owner: Option<OwnerReference>,
    /// Back-reference labels (cluster-repository name/UID) for `ClusterRepository`.
    pub extra_labels: BTreeMap<String, String>,
    /// The repository's OWN namespace (`Some` for a namespaced `Repository`,
    /// `None` for a `ClusterRepository`) — the referrer namespace for resolving
    /// the backend's `tls.caBundleRef` ConfigMap (see
    /// [`crate::io::resolve_backend_ca`]'s namespace rule).
    pub repo_namespace: Option<String>,
    /// The operator's own namespace (`KOPIUR_NAMESPACE`), where a
    /// `ClusterRepository`'s `tls.caBundleRef` ConfigMap lives.
    pub operator_namespace: Option<String>,
    /// Whether the owner is cluster-scoped (drives creds mirroring + no owner refs).
    pub is_cluster: bool,
    /// Mover image (carries the kopia binary + embedded UI) for the server pod.
    pub image: &'a str,
    /// Image pull policy (e.g. `IfNotPresent` for a kind-loaded image).
    pub image_pull_policy: Option<&'a str>,
    /// `imagePullSecrets` (Secret names) for the server pod (#579).
    pub image_pull_secrets: &'a [k8s_openapi::api::core::v1::LocalObjectReference],
    /// ServiceAccount for the server pod (`None` → namespace default).
    pub service_account: Option<&'a str>,
}

/// The `status.server` merge body for an outcome, or `None` when there is nothing
/// to pin (`Noop`). `Cleared` emits an explicit `null` so the block is removed.
pub fn server_status_json(outcome: &ServerOutcome) -> Option<serde_json::Value> {
    match outcome {
        ServerOutcome::Active(p) => Some(serde_json::json!({
            "server": {
                "endpoint": p.endpoint,
                "namespace": p.namespace,
                "authMode": p.auth_mode,
                "readOnly": p.read_only,
                "generatedSecretRef": p.generated_secret_ref.as_ref().map(|n| serde_json::json!({ "name": n })),
            }
        })),
        ServerOutcome::Cleared => Some(serde_json::json!({ "server": null })),
        ServerOutcome::TeardownIncomplete | ServerOutcome::Noop => None,
    }
}

/// Reconcile the kopia server for one repository: apply / migrate / teardown the
/// Deployment+Service+ConfigMap (+ generated Secret, + mirrored creds for cluster
/// repos) per [`plan_server`]. The pure builders above do the object construction;
/// this is the thin IO that the unit tests don't exercise.
pub async fn reconcile_server(
    rc: &ServerReconcileCtx<'_>,
) -> crate::error::Result<ServerReconciled> {
    let name = server_object_name(rc.instance);
    let gen_secret = generated_secret_name(rc.instance);

    match plan_server(
        rc.target_namespace.as_deref(),
        rc.observed_namespace.as_deref(),
    ) {
        ServerAction::Noop => Ok(ServerReconciled::plain(ServerOutcome::Noop)),
        ServerAction::Teardown { namespace } => {
            let legacy = teardown_in(rc, &namespace, &name, &gen_secret).await?;
            // Not `Cleared` until the legacy objects are gone too: clearing
            // the status would be the last time anyone looked for them.
            let outcome = match legacy.unsettled {
                Some(_) => ServerOutcome::TeardownIncomplete,
                None => ServerOutcome::Cleared,
            };
            Ok(ServerReconciled { outcome, legacy })
        }
        ServerAction::Migrate { from, to } => {
            // The old namespace must be clean before the server moves on: once
            // the status pins `to`, nothing looks in `from` again.
            let left = teardown_in(rc, &from, &name, &gen_secret).await?;
            if let Some(err) = left.unsettled {
                return Err(err);
            }
            let pin = ensure_in(rc, &to).await?;
            Ok(ServerReconciled {
                outcome: ServerOutcome::Active(pin),
                legacy: reap_legacy(rc, &to).await,
            })
        }
        ServerAction::Ensure { namespace } => {
            let pin = ensure_in(rc, &namespace).await?;
            Ok(ServerReconciled {
                outcome: ServerOutcome::Active(pin),
                legacy: reap_legacy(rc, &namespace).await,
            })
        }
    }
}

/// Map a kopia web-UI Secret write/delete failure to an actionable error. A `403`
/// means the operator lacks the `secrets` create/patch/delete RBAC the server
/// feature needs (the generated-auth Secret, the cross-namespace credentials mirror,
/// and their teardown delete); point the admin at the Helm toggle that grants it.
/// Other errors pass through unchanged. Transient (re-driven once RBAC is fixed), so
/// it surfaces on the repository's status condition rather than hard-stopping.
pub(super) fn map_server_secret_error(
    e: crate::error::Error,
    secret: &str,
    namespace: &str,
) -> crate::error::Error {
    use crate::error::Error;
    if let Error::Kube(kube::Error::Api(resp)) = &e
        && resp.code == 403
    {
        return Error::MissingDependency(format!(
            "the operator may not write the kopia web-UI Secret `{secret}` in namespace \
             `{namespace}` (HTTP 403). Fix: set `{flag}: true` in the Helm chart, or remove \
             `spec.server` from the repository.",
            flag = crate::consts::KOPIA_UI_FLAG,
        ));
    }
    e
}

/// The UID that marks this repository's server objects: the owner reference's
/// (namespaced `Repository`) or the `ClusterRepository` back-reference label's.
/// Empty when neither is known, which owns nothing.
fn owner_uid<'a>(rc: &'a ServerReconcileCtx<'_>) -> &'a str {
    rc.owner
        .as_ref()
        .map(|o| o.uid.as_str())
        .or_else(|| {
            rc.extra_labels
                .get(crate::consts::CLUSTER_REPOSITORY_UID_LABEL)
                .map(String::as_str)
        })
        .unwrap_or_default()
}

/// Reap the objects this server left under pre-#887 names (#887).
async fn reap_legacy(rc: &ServerReconcileCtx<'_>, namespace: &str) -> super::legacy::LegacyReap {
    super::legacy::reap_legacy_server_objects(rc.client, namespace, rc.instance, owner_uid(rc))
        .await
}

/// Delete the server's objects in `namespace`, current names and pre-#887
/// ones. `Err` for a failure on the current objects; a legacy object that
/// could not be reaped is reported in the returned sweep.
async fn teardown_in(
    rc: &ServerReconcileCtx<'_>,
    namespace: &str,
    name: &str,
    gen_secret: &str,
) -> crate::error::Result<super::legacy::LegacyReap> {
    use crate::io;
    // Deployment + Service + ConfigMap + the generated-auth Secret. A 403 here is the
    // Secret delete (Deployment/Service/ConfigMap delete is always granted); map it to
    // the actionable kopiaUi-flag hint.
    io::delete_server_objects(rc.client, namespace, name, Some(gen_secret))
        .await
        .map_err(|e| map_server_secret_error(e, gen_secret, namespace))?;
    // The mirrored creds Secrets (cluster-repo cross-namespace case) are
    // operator-owned; delete every slot.
    if rc.is_cluster {
        delete_mirrored_creds(rc.client, namespace, rc.instance).await?;
    }
    Ok(reap_legacy(rc, namespace).await)
}

/// Delete every credential-mirror slot (`0..=MAX_CREDS_IDX`) of `instance`'s
/// server in `namespace`. Shared by [`teardown_in`] and the `ClusterRepository`
/// finalizer so the two delete paths cannot drift; 404s are no-ops.
pub async fn delete_mirrored_creds(
    client: &kube::Client,
    namespace: &str,
    instance: &str,
) -> crate::error::Result<()> {
    for idx in 0..=kopiur_api::creds::MAX_CREDS_IDX {
        let name = mirrored_creds_secret_name(instance, idx);
        crate::io::delete_secret_if_present(client, namespace, &name)
            .await
            .map_err(|e| map_server_secret_error(e, &name, namespace))?;
    }
    Ok(())
}
