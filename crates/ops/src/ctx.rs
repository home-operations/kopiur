//! The connected-client context every operation is threaded through: a kube
//! client plus the resolved namespace scope. Building it is the caller's job
//! (the CLI reads kubeconfig; a server reads its in-cluster credentials).

use kube::api::{Api, PatchParams};
use kube::core::NamespaceResourceScope;
use kube::{Client, Resource};

/// Where a list-style command looks. Exhaustive — every list call site
/// `match`es this, so the `-A`/`-n` decision can never be half-applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// One namespace (from `-n` or the kubeconfig context default).
    Namespace(String),
    /// Every namespace (`-A`).
    All,
}

impl Scope {
    /// The namespace to use for namespaced *single-object* operations, and the
    /// `kubectl` flag suffix matching this scope (for error remediation text).
    pub fn flag_suffix(&self) -> String {
        match self {
            Scope::Namespace(ns) => format!(" -n {ns}"),
            Scope::All => " -A".to_string(),
        }
    }

    /// The namespace a scoped listing names; `None` when it reads every
    /// namespace. The `Option<&str>` every list error message is scoped by.
    pub fn namespace(&self) -> Option<&str> {
        match self {
            Scope::All => None,
            Scope::Namespace(ns) => Some(ns),
        }
    }
}

/// A connected client plus the resolved namespace scope.
#[derive(Clone)]
pub struct OpsCtx {
    /// The kube client, ready for `Api` construction.
    pub client: Client,
    /// The single namespace single-object commands operate in.
    pub namespace: String,
    /// The list scope (`-A` vs the resolved namespace).
    pub scope: Scope,
    /// The Kubernetes field manager stamped on every patch/create this context
    /// performs, so `kubectl get -o yaml --show-managed-fields` names the tool
    /// that made the change. The CLI sets `"kubectl-kopiur"`; a server names
    /// itself, so the two front ends are distinguishable in an audit trail.
    pub field_manager: String,
}

impl OpsCtx {
    /// An `Api` for a namespaced kind in this context's list scope:
    /// [`Api::all`] under `-A`, [`Api::namespaced`] otherwise. The one place
    /// the `-A`/`-n` decision becomes an `Api`.
    pub fn scoped_api<K>(&self) -> Api<K>
    where
        K: Resource<Scope = NamespaceResourceScope>,
        K::DynamicType: Default,
    {
        match &self.scope {
            Scope::All => Api::all(self.client.clone()),
            Scope::Namespace(ns) => Api::namespaced(self.client.clone(), ns),
        }
    }
}

/// **Pure.** The `PatchParams` every kopiur client-side MERGE patch uses.
///
/// Merge, never apply: the annotations these operations stamp are requests the
/// operator consumes, not fields this tool owns — a server-side apply would
/// fight the controller for ownership of the whole annotations map. `force` is
/// therefore left off; only the attribution is set.
pub fn merge_patch_params(field_manager: &str) -> PatchParams {
    PatchParams {
        field_manager: Some(field_manager.to_string()),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests;
