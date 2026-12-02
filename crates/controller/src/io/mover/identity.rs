//! Which ServiceAccount a mover (or the kopia web-UI server) runs as: the
//! generic mover identity, a dedicated derived identity, or a workload-identity
//! ServiceAccount the backend names — and ensuring its RBAC before launch.

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::ServiceAccount;
use k8s_openapi::api::rbac::v1::RoleBinding;
use kube::Api;

use super::{
    SNAPSHOT_REPLICATION_MOVER_SUFFIX, build_mover_rolebinding, build_mover_service_account,
    build_wi_rolebinding, derived_mover_name, ensure_mover_rbac, wi_rolebinding_named,
};
use crate::error::{Error, Result};
use crate::io::apply;

/// Derive the dedicated snapshot-replication mover role/ServiceAccount name
/// from the configured generic mover role name (`ctx.mover_clusterrole`, the
/// chart's `<moverBaseName>-mover`). The default `kopiur-mover` yields
/// `kopiur-snapshot-replication-mover` — the exact name `cargo xtask gen-rbac`
/// ships and the Helm `kopiur.snapshotReplicationMoverName` helper renders, so
/// the runtime RoleBinding always references the role the install actually
/// carries. See [`derived_mover_name`] for the shared scheme (and for what a
/// custom role name without the `-mover` suffix yields).
pub fn snapshot_replication_mover_name(base: &str) -> String {
    derived_mover_name(base, SNAPSHOT_REPLICATION_MOVER_SUFFIX)
}

/// Resolve the identity the **snapshot-replication** mover Job runs as and
/// ensure its RBAC — the dedicated-SA sibling of [`ensure_mover_identity`].
///
/// This mover creates and DELETES `Snapshot` CRs (copy-CR reconciliation +
/// pruning), verbs the generic `kopiur-mover` role must never hold: a
/// compromised generic mover pod holding namespace-wide Snapshot delete could
/// erase every backup record in the namespace. So this Job runs as a dedicated
/// `…-snapshot-replication-mover` ServiceAccount bound to the equally dedicated
/// role (shipped by `gen-rbac` / the chart), minted here per namespace exactly
/// like the generic pair.
///
/// Workload-identity backends still win the SA choice (the cloud federation
/// names the SA the pod must run as); the DEDICATED role is then bound to the
/// user's SA under a distinct `kopiur-srepl-mover-wi-<sa>` binding name —
/// RoleBinding `roleRef` is immutable, so reusing the generic
/// `kopiur-mover-wi-<sa>` binding would 422 (or silently fight) whenever both
/// movers share one WI ServiceAccount.
pub async fn ensure_snapshot_replication_mover_identity(
    client: &kube::Client,
    ns: &str,
    backends: &[&kopiur_api::backend::Backend],
    mover_role_base: &str,
    role_kind: &str,
) -> Result<MoverRunIdentity> {
    ensure_dedicated_mover_identity(
        client,
        ns,
        backends,
        snapshot_replication_mover_name(mover_role_base),
        "kopiur-srepl-mover-wi-",
        role_kind,
    )
    .await
}

/// The workload-identity choice for ONE pod that touches `backends`: the first
/// workload-identity backend names the ServiceAccount (admission guarantees a
/// both-workload-identity pair agrees) and its cloud picks the missing-SA hint,
/// while the Azure label is OR'd across all of them (an S3-WI → Azure-WI
/// replication still needs it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WiChoice {
    /// The user's ServiceAccount the pod must run as.
    pub sa: String,
    /// The first workload-identity backend's cloud (the annotation hint).
    pub first_cloud: kopiur_api::creds::WorkloadIdentityCloud,
    /// Whether any workload-identity backend federates with Azure.
    pub azure: bool,
}

/// Select the [`WiChoice`] for a pod touching `backends`; `None` when no backend
/// uses workload identity. Pure.
pub fn select_workload_identity(backends: &[&kopiur_api::backend::Backend]) -> Option<WiChoice> {
    use kopiur_api::creds::{WorkloadIdentityCloud, backend_workload_identity};
    let wi: Vec<_> = backends
        .iter()
        .filter_map(|b| backend_workload_identity(b))
        .collect();
    let (first, first_cloud) = wi.first()?;
    Some(WiChoice {
        sa: first.service_account_name.clone(),
        first_cloud: *first_cloud,
        azure: wi
            .iter()
            .any(|(_, cloud)| *cloud == WorkloadIdentityCloud::Azure),
    })
}

/// Preflight a workload-identity ServiceAccount in `sa_ns`, where the pod runs:
/// it must already exist (user-created, cloud-annotated — kopiur never applies
/// it, SSA would contend with the user-owned annotations). A pod naming a
/// missing SA `FailedCreate`s with no pod and hangs, so absence is
/// [`Error::MissingDependency`] with the what/why/fix message naming `consumer`.
pub(crate) async fn preflight_wi_sa(
    client: &kube::Client,
    sa_ns: &str,
    choice: &WiChoice,
    consumer: &str,
) -> Result<()> {
    let sa_api: Api<ServiceAccount> = Api::namespaced(client.clone(), sa_ns);
    match sa_api.get_opt(&choice.sa).await.map_err(Error::Kube)? {
        Some(_) => Ok(()),
        None => Err(Error::MissingDependency(
            missing_workload_identity_sa_message(&choice.sa, sa_ns, choice.first_cloud, consumer),
        )),
    }
}

/// The shared body of the DEDICATED-identity movers (stream,
/// snapshot-replication): with no workload identity, mint the `dedicated`
/// SA + RoleBinding; otherwise preflight the user's SA and bind the dedicated
/// role to it under `<wi_rb_prefix><sa>` — a distinct binding name per mover
/// kind, because RoleBinding `roleRef` is immutable and two movers sharing one
/// WI ServiceAccount would otherwise fight over one binding.
pub(super) async fn ensure_dedicated_mover_identity(
    client: &kube::Client,
    ns: &str,
    backends: &[&kopiur_api::backend::Backend],
    dedicated: String,
    wi_rb_prefix: &'static str,
    role_kind: &str,
) -> Result<MoverRunIdentity> {
    let Some(choice) = select_workload_identity(backends) else {
        ensure_mover_rbac(client, ns, &dedicated, role_kind, &dedicated).await?;
        return Ok(MoverRunIdentity {
            service_account: Some(dedicated),
            azure_workload_identity: false,
        });
    };
    preflight_wi_sa(client, ns, &choice, WI_CONSUMER_MOVER).await?;
    let mut rb = build_mover_rolebinding(ns, &choice.sa, role_kind, &dedicated);
    rb.metadata.name = Some(wi_rolebinding_named(wi_rb_prefix, &choice.sa));
    let rb_name = rb.metadata.name.clone().unwrap_or_default();
    let rb_api: Api<RoleBinding> = Api::namespaced(client.clone(), ns);
    apply(&rb_api, &rb_name, &rb).await?;
    Ok(MoverRunIdentity {
        service_account: Some(choice.sa),
        azure_workload_identity: choice.azure,
    })
}

/// 8-hex-char content hash for name truncation (same idiom as the
/// maintenance/verification job names, which use `crate::naming::short_hash`).
///
/// Deliberately NOT consolidated onto `crate::naming::short_hash` (FNV-1a):
/// this one predates it and uses `DefaultHasher` (SipHash), whose output is
/// not guaranteed stable across Rust releases. Switching algorithms would
/// rename any existing over-budget `kopiur-mover-wi-*` RoleBinding on upgrade
/// and orphan the old one. Tracked as a follow-up (needs a migration story).
pub(super) fn short_hash(s: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    format!("{:08x}", h.finish() as u32)
}

/// The actionable message for a workload-identity ServiceAccount that does not
/// exist in the consumer's namespace (what / why / how-to-fix). Pure so the exact
/// text is unit-asserted. `cloud` selects the annotation hint the user needs;
/// `consumer` names the pod that needs the SA (`"the mover Job"`, `"the kopia
/// web-UI server (spec.server)"`) so the user knows WHICH namespace matters.
pub fn missing_workload_identity_sa_message(
    sa: &str,
    ns: &str,
    cloud: kopiur_api::creds::WorkloadIdentityCloud,
    consumer: &str,
) -> String {
    use kopiur_api::creds::WorkloadIdentityCloud;
    let annotation = match cloud {
        WorkloadIdentityCloud::S3 => {
            "eks.amazonaws.com/role-arn (IRSA) or an EKS Pod Identity \
                                      association"
        }
        WorkloadIdentityCloud::Azure => "azure.workload.identity/client-id",
        WorkloadIdentityCloud::Gcs => "iam.gke.io/gcp-service-account",
    };
    format!(
        "workload-identity ServiceAccount `{sa}` does not exist in namespace `{ns}` where \
         {consumer} runs; kopiur never creates it. Fix: create ServiceAccount `{sa}` in `{ns}` \
         with the federation binding ({annotation})."
    )
}

/// The consumer phrase every mover launch site passes to
/// [`missing_workload_identity_sa_message`].
pub const WI_CONSUMER_MOVER: &str = "the mover Job";

/// The consumer phrase the kopia web-UI server passes to
/// [`missing_workload_identity_sa_message`].
pub const WI_CONSUMER_SERVER: &str = "the kopia web-UI server (spec.server)";

/// The identity a mover Job runs as, resolved from the repository backend(s):
/// either the user's workload-identity ServiceAccount or the operator-minted
/// mover SA. `azure_workload_identity` flags that the pod must carry the
/// azure-workload-identity opt-in label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoverRunIdentity {
    /// The ServiceAccount the mover Job runs as (`None` only when the operator
    /// is configured without a mover SA and no workload identity is in play).
    pub service_account: Option<String>,
    /// Whether any workload-identity backend federates with Azure, so the pod
    /// needs the `azure.workload.identity/use: "true"` label for the azure
    /// webhook to inject the credential env.
    pub azure_workload_identity: bool,
}

impl MoverRunIdentity {
    /// Stamp the pod-reaching labels this identity requires onto a mover Job's
    /// label set (today: the azure-workload-identity opt-in).
    pub fn decorate_labels(&self, labels: &mut BTreeMap<String, String>) {
        if self.azure_workload_identity {
            labels.insert(
                kopiur_api::consts::AZURE_WORKLOAD_IDENTITY_LABEL.to_string(),
                kopiur_api::consts::AZURE_WORKLOAD_IDENTITY_LABEL_VALUE.to_string(),
            );
        }
    }
}

/// Resolve the identity a mover Job runs as and ensure its RBAC, in the Job's
/// namespace `ns`. The single launch-site helper (every reconciler calls this
/// instead of `ensure_mover_rbac` directly):
///
/// * A backend with `auth.workloadIdentity` ⇒ the Job runs as the **user's**
///   ServiceAccount. The SA is preflighted with a `get` (a Job naming a missing
///   SA `FailedCreate`s with no pod and hangs) and **never applied** — its
///   cloud annotations are user-owned; SSA would contend with them. Absent ⇒
///   `Error::MissingDependency` with the what/why/fix message. Present ⇒ the
///   mover role is bound to it (the mover PATCHes `*/status` and its result
///   ConfigMap at runtime regardless of which SA it runs as).
/// * Otherwise ⇒ today's behavior: mint the operator's mover SA + RoleBinding.
///
/// `backends` carries every backend the one mover pod touches — one for every
/// reconciler except replication, which passes source **and** destination. The
/// first workload-identity backend names the SA (admission guarantees a
/// both-workload-identity pair agrees), while the Azure label is OR'd across
/// all of them (an S3-WI → Azure-WI replication still needs the label).
pub async fn ensure_mover_identity(
    client: &kube::Client,
    ns: &str,
    backends: &[&kopiur_api::backend::Backend],
    ctx_sa: Option<&str>,
    role_kind: &str,
    role_name: &str,
) -> Result<MoverRunIdentity> {
    let Some(choice) = select_workload_identity(backends) else {
        if let Some(sa) = ctx_sa {
            ensure_mover_rbac(client, ns, sa, role_kind, role_name).await?;
        }
        return Ok(MoverRunIdentity {
            service_account: ctx_sa.map(str::to_string),
            azure_workload_identity: false,
        });
    };
    preflight_wi_sa(client, ns, &choice, WI_CONSUMER_MOVER).await?;
    let rb = build_wi_rolebinding(ns, &choice.sa, role_kind, role_name);
    let rb_name = rb.metadata.name.clone().unwrap_or_default();
    let rb_api: Api<RoleBinding> = Api::namespaced(client.clone(), ns);
    apply(&rb_api, &rb_name, &rb).await?;
    Ok(MoverRunIdentity {
        service_account: Some(choice.sa),
        azure_workload_identity: choice.azure,
    })
}

/// Resolve the identity the kopia web-UI server Deployment runs as, in the server
/// namespace `ns` — the server sibling of [`ensure_mover_identity`] (#416: the
/// server used to receive `ctx.mover_service_account` verbatim, so a
/// workload-identity backend could never connect and a `ClusterRepository` server
/// in a namespace no mover had visited referenced a nonexistent SA).
///
/// * A backend with `auth.workloadIdentity` ⇒ the pod runs as the **user's**
///   ServiceAccount, preflighted with a `get` and never applied (its
///   cloud-federation annotations are user-owned; SSA would contend with them).
///   Absent ⇒ [`Error::MissingDependency`] with the what/why/fix message. Unlike
///   movers, NO RoleBinding is created: the `serve` entrypoint makes zero
///   Kubernetes API calls, so binding the mover role's `*/status` PATCH verbs to
///   a long-lived, user-facing pod would be a gratuitous privilege grant.
/// * Otherwise, with a configured mover SA ⇒ the SA is minted (SA only — no
///   RoleBinding, same least-privilege rationale) so the Deployment never
///   references a ServiceAccount that does not exist. If a mover later runs in
///   the namespace, [`ensure_mover_rbac`] adds its binding idempotently.
/// * No workload identity and no configured SA ⇒ the namespace default SA.
pub async fn ensure_server_identity(
    client: &kube::Client,
    ns: &str,
    backend: &kopiur_api::backend::Backend,
    ctx_sa: Option<&str>,
) -> Result<MoverRunIdentity> {
    let Some(choice) = select_workload_identity(&[backend]) else {
        if let Some(sa_name) = ctx_sa {
            let sa = build_mover_service_account(ns, sa_name);
            let sa_api: Api<ServiceAccount> = Api::namespaced(client.clone(), ns);
            apply(&sa_api, sa_name, &sa).await?;
        }
        return Ok(MoverRunIdentity {
            service_account: ctx_sa.map(str::to_string),
            azure_workload_identity: false,
        });
    };
    preflight_wi_sa(client, ns, &choice, WI_CONSUMER_SERVER).await?;
    Ok(MoverRunIdentity {
        service_account: Some(choice.sa),
        azure_workload_identity: choice.azure,
    })
}
