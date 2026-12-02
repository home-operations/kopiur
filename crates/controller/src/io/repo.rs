//! Repository resolution and repository-facing IO: resolving a consumer's
//! reference ([`resolve`]), its TLS CA bundle ([`ca`]), readiness and preflight
//! inputs ([`readiness`]), annotation requests ([`requests`]), the password
//! Secret ([`credentials`]), plus the mover throttle and namespace-teardown
//! checks.

use kube::Api;

use kopiur_api::common::{MoverDefaults, Throttle};

use crate::error::{Error, Result};

mod ca;
mod credentials;
mod readiness;
mod requests;
mod resolve;

pub use ca::*;
pub use credentials::*;
pub use readiness::*;
pub use requests::*;
pub use resolve::*;

/// Resolve the mover work-spec throttle from a repository's `moverDefaults.throttle`
/// (ADR-0005 §13(e)). Thin wrapper over the single tested mapping so the field is
/// never inert; an absent throttle yields an empty spec (the mover skips the call).
pub fn throttle_spec(defaults: Option<&MoverDefaults>) -> kopiur_mover::workspec::ThrottleSpec {
    kopiur_mover::workspec::ThrottleSpec::from_mover_defaults(defaults)
}

/// Resolve ONE side's throttle for a two-repository run (a `SnapshotReplication`
/// migrate, a seed): that side's repository `moverDefaults.throttle` overlaid by
/// the CR's own per-side override, **field by field**.
///
/// Field-wise, not block-wise, because the two layers answer different questions:
/// the repository default says "never let anything hammer this backend harder
/// than X", the CR override says "and this particular run is the one I want to
/// hold back further". Replacing the whole block would silently drop the repo's
/// other caps the moment a CR pinned one knob — the classic partial-override
/// footgun that `resolve_mover` avoids for every other `moverDefaults` field.
///
/// Both absent ⇒ an empty spec, which the mover reads as "skip `throttle set`
/// entirely" (kopia keeps whatever limits its config already carries).
pub fn merged_throttle(
    defaults: Option<&MoverDefaults>,
    override_: Option<&Throttle>,
) -> kopiur_mover::workspec::ThrottleSpec {
    let base = throttle_spec(defaults);
    let Some(o) = override_ else { return base };
    kopiur_mover::workspec::ThrottleSpec {
        upload_bytes_per_second: o.upload_bytes_per_second.or(base.upload_bytes_per_second),
        download_bytes_per_second: o
            .download_bytes_per_second
            .or(base.download_bytes_per_second),
        read_ops_per_second: o.read_ops_per_second.or(base.read_ops_per_second),
        write_ops_per_second: o.write_ops_per_second.or(base.write_ops_per_second),
    }
}

/// Whether the named `Namespace` is being torn down — its `deletionTimestamp` is
/// set, or its `status.phase` is `Terminating`. Used by the `Snapshot` finalizer to
/// decide the namespace-deletion cascade (ADR-0005 §5). A missing Namespace (already
/// gone) counts as terminating — the namespace is clearly being removed. A transient
/// read error propagates so the caller can back off rather than guess — EXCEPT a
/// `403`: a namespaced-scope install has Role-only RBAC and can never read the
/// (cluster-scoped) Namespace, and blocking every Snapshot deletion on that would
/// wedge finalizers forever. There the answer is "not terminating" (normal deletion
/// semantics apply) — and if the namespace really is going away, the operator in it
/// is going away too.
pub async fn namespace_is_terminating(client: &kube::Client, namespace: &str) -> Result<bool> {
    use k8s_openapi::api::core::v1::Namespace;
    let api: Api<Namespace> = Api::all(client.clone());
    let got = match api.get_opt(namespace).await {
        Ok(got) => got,
        Err(kube::Error::Api(e)) if e.code == 403 => {
            tracing::debug!(
                namespace,
                "cannot read Namespace (namespaced install); assuming not terminating"
            );
            return Ok(false);
        }
        Err(e) => return Err(Error::Kube(e)),
    };
    match got {
        None => Ok(true),
        Some(ns) => {
            let has_ts = ns.metadata.deletion_timestamp.is_some();
            let terminating = ns
                .status
                .as_ref()
                .and_then(|s| s.phase.as_deref())
                .map(|p| p == "Terminating")
                .unwrap_or(false);
            Ok(has_ts || terminating)
        }
    }
}

pub use kopiur_api::creds::backend_auth_secret_ref;

pub use kopiur_api::creds::{CredsSecretRef, mover_creds_secret_refs, mover_creds_secrets};

// The pure Backend → mover-shape projections (filesystem path/volume, TLS CA
// ConfigMap) moved to `kopiur_mover::repo_meta` (next to the work-spec contract)
// so the kubectl-plugin browse spawner can use them without a controller
// dependency. Re-exported so controller call sites keep their `io::*` paths.
pub use kopiur_mover::repo_meta::{
    backend_tls_ca_configmap, filesystem_repo_mount_source, filesystem_repo_path,
    filesystem_repo_volume,
};

#[cfg(test)]
mod tests;
