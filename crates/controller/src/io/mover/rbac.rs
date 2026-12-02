//! The per-namespace mover RBAC objects: the mover `ServiceAccount` and the
//! `RoleBinding`s (generic and workload-identity) granting it the mover role.

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::ServiceAccount;
use k8s_openapi::api::rbac::v1::{RoleBinding, RoleRef, Subject};
use kube::Api;
use kube::core::ObjectMeta;

use super::short_hash;
use crate::error::Result;
use crate::io::apply;

/// Labels marking the per-namespace mover RBAC objects as kopiur-managed.
fn mover_managed_labels() -> BTreeMap<String, String> {
    crate::io::finalizer::child_labels(&[(crate::consts::COMPONENT_LABEL, "mover")])
}

/// Build the least-privilege mover `ServiceAccount` for namespace `ns`. Pure (no
/// IO) so the shape is unit-testable. The mover Job runs as this SA; it is minted
/// per workload namespace because a mover Job runs there, not in the operator's
/// namespace where the operator SA lives.
pub fn build_mover_service_account(ns: &str, name: &str) -> ServiceAccount {
    ServiceAccount {
        metadata: ObjectMeta {
            name: Some(name.to_string()),
            namespace: Some(ns.to_string()),
            labels: Some(mover_managed_labels()),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Build the `RoleBinding` that grants the mover SA the mover role within `ns`.
/// `role_kind` is `ClusterRole` (cluster install: one shared role bound per
/// namespace) or `Role` (namespaced install: a role in the operator namespace).
/// Pure (no IO) so the subject/roleRef wiring is unit-testable.
pub fn build_mover_rolebinding(
    ns: &str,
    sa_name: &str,
    role_kind: &str,
    role_name: &str,
) -> RoleBinding {
    RoleBinding {
        metadata: ObjectMeta {
            name: Some(sa_name.to_string()),
            namespace: Some(ns.to_string()),
            labels: Some(mover_managed_labels()),
            ..Default::default()
        },
        role_ref: RoleRef {
            api_group: "rbac.authorization.k8s.io".to_string(),
            kind: role_kind.to_string(),
            name: role_name.to_string(),
        },
        subjects: Some(vec![Subject {
            kind: "ServiceAccount".to_string(),
            name: sa_name.to_string(),
            namespace: Some(ns.to_string()),
            api_group: None,
        }]),
    }
}

/// Ensure the mover `ServiceAccount` + its `RoleBinding` exist in `ns` (the mover
/// Job's namespace). Idempotent server-side apply — reconcilers call this before
/// every mover Job so the SA is present in the workload namespace (else the Job
/// `FailedCreate`s with `serviceaccount ... not found` and never schedules a pod).
/// The objects are kopiur-managed and shared across all mover Jobs in the
/// namespace (no owner reference, so deleting one Snapshot does not revoke them).
///
/// **Nothing reaps these**, deliberately: they are shared per-namespace
/// infrastructure, the operator holds no `delete` on `serviceaccounts` or
/// `rolebindings` (see `deploy/rbac/operator-clusterrole.yaml` — granting it would
/// be cluster-wide SA deletion), and a reap keyed on "no consumer remains" would
/// flap against a GitOps prune-then-apply cycle. For the generic and
/// snapshot-replication movers the residue is inert: the SA holds only status-patch
/// verbs.
///
/// For the STREAM mover it is not inert — the residue IS the `pods/exec` privilege,
/// and it outlives both the policy and the namespace opt-in annotation. Withdrawing
/// that opt-in stops new stream Jobs; it does not take the grant back. That is a
/// documented, explicit two-command revoke (`docs/src/content/docs/stream-sources.mdx`
/// "Revoking the opt-in", `docs/src/content/docs/rbac.md`), NOT something this function undoes.
pub async fn ensure_mover_rbac(
    client: &kube::Client,
    ns: &str,
    sa_name: &str,
    role_kind: &str,
    role_name: &str,
) -> Result<()> {
    let sa = build_mover_service_account(ns, sa_name);
    let sa_api: Api<ServiceAccount> = Api::namespaced(client.clone(), ns);
    apply(&sa_api, sa_name, &sa).await?;

    let rb = build_mover_rolebinding(ns, sa_name, role_kind, role_name);
    let rb_api: Api<RoleBinding> = Api::namespaced(client.clone(), ns);
    apply(&rb_api, sa_name, &rb).await?;
    Ok(())
}

/// Build the `RoleBinding` that grants a user-supplied **workload-identity**
/// ServiceAccount the mover role within `ns`. Named `kopiur-mover-wi-<sa>` —
/// distinct from the minted-SA binding (named after the mover SA) so the two
/// can never clobber each other, and truncated-with-hash when a long SA name
/// would overflow the 253-char object-name limit. Pure (no IO) so the
/// subject/roleRef wiring is unit-testable.
pub fn build_wi_rolebinding(
    ns: &str,
    wi_sa: &str,
    role_kind: &str,
    role_name: &str,
) -> RoleBinding {
    let mut rb = build_mover_rolebinding(ns, wi_sa, role_kind, role_name);
    rb.metadata.name = Some(wi_rolebinding_name(wi_sa));
    rb
}

/// Deterministic, ≤253-char name for the workload-identity RoleBinding:
/// `kopiur-mover-wi-<sa>`, truncating the SA component and appending a stable
/// hash when the full name would overflow.
pub fn wi_rolebinding_name(wi_sa: &str) -> String {
    wi_rolebinding_named("kopiur-mover-wi-", wi_sa)
}

/// The [`wi_rolebinding_name`] scheme under an arbitrary prefix (shared with
/// the snapshot-replication mover's distinct WI binding).
pub(in crate::io) fn wi_rolebinding_named(prefix: &str, wi_sa: &str) -> String {
    const MAX: usize = 253;
    let budget = MAX - prefix.len();
    if wi_sa.len() <= budget {
        format!("{prefix}{wi_sa}")
    } else {
        let hash = short_hash(wi_sa); // 8 hex chars
        let keep = budget.saturating_sub(hash.len() + 1); // room for "-<hash>"
        let trunc: String = wi_sa.chars().take(keep).collect();
        format!("{prefix}{trunc}-{hash}")
    }
}
