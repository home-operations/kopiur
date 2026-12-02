//! The identity a central mover Job runs as, and its RBAC in the workload
//! namespace.

use super::*;

use k8s_openapi::api::core::v1::ServiceAccount;
use k8s_openapi::api::rbac::v1::RoleBinding;

use crate::io::apply::apply;
use crate::io::mover::{
    MoverRunIdentity, build_mover_rolebinding, build_mover_service_account, wi_rolebinding_named,
};

/// Build the `RoleBinding` in the WORKLOAD namespace `workload_ns` that lets the
/// central mover's ServiceAccount (`sa_name` in `central_ns`) patch the status of
/// the `Snapshot` it backs up. The role carries `snapshots/status` only.
pub fn build_central_status_binding(
    workload_ns: &str,
    binding_name: &str,
    sa_name: &str,
    central_ns: &str,
    role_name: &str,
) -> RoleBinding {
    let mut rb = build_mover_rolebinding(workload_ns, sa_name, "ClusterRole", role_name);
    rb.metadata.name = Some(binding_name.to_string());
    if let Some(subject) = rb.subjects.as_mut().and_then(|s| s.first_mut()) {
        subject.namespace = Some(central_ns.to_string());
    }
    rb
}

/// Resolve the identity a CENTRAL mover Job runs as and ensure its RBAC: the
/// central sibling of [`crate::io::ensure_mover_identity`].
///
/// The Job runs in `central_ns` but patches a `Snapshot` in `workload_ns`, so the
/// ServiceAccount lives in the former and its RoleBinding in the latter. It is a
/// dedicated `…-central-mover` identity bound to an equally dedicated role that
/// holds `snapshots/status` and nothing else: one ServiceAccount serves every
/// centrally backed-up namespace, so it must not accumulate the generic mover
/// role's `configmaps` verbs across all of them.
///
/// A workload-identity backend names the user's ServiceAccount instead, which
/// must exist in `central_ns` (the pod runs there).
pub async fn ensure_central_mover_identity(
    client: &kube::Client,
    central_ns: &str,
    workload_ns: &str,
    backends: &[&kopiur_api::backend::Backend],
    mover_role_base: &str,
) -> Result<MoverRunIdentity> {
    let dedicated = central_mover_name(mover_role_base);
    let rb_api: Api<RoleBinding> = Api::namespaced(client.clone(), workload_ns);
    let Some(choice) = crate::io::mover::select_workload_identity(backends) else {
        let sa_api: Api<ServiceAccount> = Api::namespaced(client.clone(), central_ns);
        let sa = build_mover_service_account(central_ns, &dedicated);
        apply(&sa_api, &dedicated, &sa).await?;
        let rb = build_central_status_binding(
            workload_ns,
            &dedicated,
            &dedicated,
            central_ns,
            &dedicated,
        );
        apply(&rb_api, &dedicated, &rb).await?;
        return Ok(MoverRunIdentity {
            service_account: Some(dedicated),
            azure_workload_identity: false,
        });
    };
    // The pod runs in `central_ns`, so that is where the user's SA must exist.
    crate::io::mover::preflight_wi_sa(
        client,
        central_ns,
        &choice,
        crate::io::mover::WI_CONSUMER_MOVER,
    )
    .await?;
    let rb_name = wi_rolebinding_named("kopiur-central-mover-wi-", &choice.sa);
    let rb =
        build_central_status_binding(workload_ns, &rb_name, &choice.sa, central_ns, &dedicated);
    apply(&rb_api, &rb_name, &rb).await?;
    Ok(MoverRunIdentity {
        service_account: Some(choice.sa),
        azure_workload_identity: choice.azure,
    })
}
