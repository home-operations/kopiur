//! Mover-shaped surfaces: `MoverSpec` resources/cache, repository cache budgets,
//! `FailurePolicy` deadlines, `moverDefaults` pod metadata, and the
//! `inheritSecurityContextFrom` refusals per kind.

use super::bounds::{NumericBound, require_min};
use crate::common::{FailurePolicy, MoverSpec};
use crate::error::{ValidationError, ValidationResult};
use k8s_openapi::api::core::v1::ResourceRequirements;
use kube_quantity::ParsedQuantity;

/// Validate a `MoverSpec`. `context` names the owning resource for the message (e.g.
/// `"Restore mover"`).
///
/// `inheritSecurityContextFrom` and the explicit `securityContext`/`podSecurityContext` are
/// **compatible**, not mutually exclusive: they are adjacent layers of the merge ladder
/// (`hardened ⊂ moverDefaults ⊂ inherited ⊂ explicit`), so the explicit context overrides the
/// inherited one field-wise and fills whatever the workload does not pin — and stands in alone
/// when inheritance cannot resolve a pod.
///
/// This pair used to be rejected here, on the rationale that "the mover's effective contexts
/// must have a single, unambiguous source so the privileged-mover gate runs on exactly one".
/// That rationale was never true: the gate has always evaluated the *merged* product of
/// hardened + `moverDefaults` + recipe (see the callers of
/// [`crate::common::requires_privilege_resolved`]), which
/// [`crate::invariants::enforce_security_context_invariants`] normalizes first — INV-1 exists
/// precisely to reconcile an inherited `runAsUser: 0` against the hardened `runAsNonRoot:
/// true`. Merging one more layer in cannot smuggle an elevated mover past it.
pub fn validate_mover(mover: &MoverSpec, context: &str) -> ValidationResult {
    if let Some(resources) = &mover.resources {
        validate_resources(resources, context)?;
    }
    if let Some(cache) = &mover.cache {
        crate::common::validate_cache_shape(cache, &format!("{context} cache"))?;
    }
    Ok(())
}

/// Validate a repository's `moverDefaults.cache` and `maintenance.mover.cache`
/// budgets (#613) — the repository-level counterpart of the cache half of
/// [`validate_mover`]. Shape-only for legacy `*CacheSizeMb` values (see
/// [`crate::common::validate_cache_shape`]), so a stored repository keeps
/// reconciling; the capacity bound on those lives in
/// [`validate_cache_legacy_budgets`](crate::validate::validate_cache_legacy_budgets).
pub fn validate_repository_caches(
    mover_defaults: Option<&crate::common::MoverDefaults>,
    maintenance_mover: Option<&MoverSpec>,
) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    if let Some(c) = mover_defaults.and_then(|m| m.cache.as_ref())
        && let Err(e) = crate::common::validate_cache_shape(c, "spec.moverDefaults.cache")
    {
        errs.push(e);
    }
    if let Some(c) = maintenance_mover.and_then(|m| m.cache.as_ref())
        && let Err(e) = crate::common::validate_cache_shape(c, "spec.maintenance.mover.cache")
    {
        errs.push(e);
    }
    errs
}

/// The first resource key whose `requests` value exceeds its `limits` value (both present
/// and parseable), as `(key, request, limit)`. Quantity comparison uses `kube_quantity`'s
/// `ParsedQuantity` (the same `k8s-openapi` `Quantity` type the cluster uses), so
/// `"1Gi" > "512Mi"` is compared correctly across binary/SI/milli suffixes. **Best-effort:**
/// a key whose quantity fails to parse is skipped, never a false rejection.
fn requests_exceeding_limits(resources: &ResourceRequirements) -> Option<(String, String, String)> {
    let (Some(requests), Some(limits)) = (resources.requests.as_ref(), resources.limits.as_ref())
    else {
        return None;
    };
    for (key, req) in requests {
        let Some(lim) = limits.get(key) else { continue };
        let (Ok(req_p), Ok(lim_p)) = (ParsedQuantity::try_from(req), ParsedQuantity::try_from(lim))
        else {
            continue;
        };
        if req_p > lim_p {
            return Some((key.clone(), req.0.clone(), lim.0.clone()));
        }
    }
    None
}

/// Validate that a `ResourceRequirements` has no `requests > limits` for any key. A pod with
/// `requests > limits` is **rejected by the API server**, so the mover Job never creates a
/// pod and the run hangs — the same silent-wedge class as an impossible securityContext.
/// `context` names the owner (e.g. `"SnapshotPolicy mover"`).
pub fn validate_resources(resources: &ResourceRequirements, context: &str) -> ValidationResult {
    if let Some((key, req, lim)) = requests_exceeding_limits(resources) {
        return Err(ValidationError::InvalidFieldValue {
            field: format!("{context} resources.requests.{key}"),
            reason: format!(
                "request `{req}` exceeds limit `{lim}`, so the mover pod can never start. Fix: \
                 lower the request or raise the limit"
            ),
        });
    }
    Ok(())
}

/// Validate a [`FailurePolicy`]'s numeric fields are sane: `activeDeadlineSeconds` and
/// `podStartupDeadlineSeconds` must be positive (the kubelet rejects a non-positive Job
/// deadline, and a non-positive grace would fail every pod on its first reconcile);
/// `backoffLimit` must be non-negative. `context` names the owner (e.g. `"Snapshot"`).
pub fn validate_failure_policy(fp: &FailurePolicy, context: &str) -> ValidationResult {
    if let Some(d) = fp.active_deadline_seconds
        && let Some(e) = require_min(
            &format!("{context} failurePolicy.activeDeadlineSeconds"),
            d,
            NumericBound::Seconds,
        )
    {
        return Err(e);
    }
    if let Some(g) = fp.pod_startup_deadline_seconds
        && g <= 0
    {
        // Bespoke `because`: this deadline has a meaning worth naming beyond the
        // generic Seconds rationale.
        return Err(ValidationError::InvalidFieldValue {
            field: format!("{context} failurePolicy.podStartupDeadlineSeconds"),
            reason: crate::message::Diagnostic::new(format!("must be at least 1 second (got {g})"))
                .because("it is how long a mover pod may take to start before the run fails")
                .to_string(),
        });
    }
    if let Some(b) = fp.backoff_limit
        && let Some(e) = require_min(
            &format!("{context} failurePolicy.backoffLimit"),
            b.into(),
            NumericBound::BackoffCount,
        )
    {
        return Err(e);
    }
    Ok(())
}

/// Keys a user may not set in `moverDefaults.podLabels`/`podAnnotations`: anything
/// under kopiur's own domain prefix, plus the exact `app.kubernetes.io/managed-by`
/// key.
///
/// Both are keys the controller stamps itself. Extra pod metadata merges UNDER
/// kopiur's, so a collision is silently DROPPED at render time — the manifest would
/// claim a label the pod never carries. Reject it instead of ignoring it (the same
/// reasoning as the replication mover's `inheritSecurityContextFrom` refusal).
const RESERVED_POD_METADATA_KEYS: &[&str] = &["app.kubernetes.io/managed-by"];

/// kopiur's own label/annotation domain prefix. Everything under it is
/// operator-owned wire contract (see [`crate::consts`]).
const KOPIUR_KEY_PREFIX: &str = "kopiur.home-operations.com/";

/// Validate `moverDefaults.podLabels`/`podAnnotations` key sets, accumulating every
/// reserved key so a user fixes them all in one apply.
///
/// New fields, so this is safe in the shared repository aggregates the controller
/// re-runs: no stored object can carry a key this rejects.
pub fn validate_pod_metadata(defaults: &crate::common::MoverDefaults) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    for (field, map) in [
        ("moverDefaults.podLabels", defaults.pod_labels.as_ref()),
        (
            "moverDefaults.podAnnotations",
            defaults.pod_annotations.as_ref(),
        ),
    ] {
        let Some(map) = map else { continue };
        for key in map.keys() {
            let reserved = key.starts_with(KOPIUR_KEY_PREFIX)
                || RESERVED_POD_METADATA_KEYS.contains(&key.as_str());
            if reserved {
                errs.push(ValidationError::InvalidFieldValue {
                    field: format!("{field}[{key:?}]"),
                    reason: format!(
                        "{key:?} is reserved by kopiur and would be overwritten. Fix: use a key \
                         outside `{KOPIUR_KEY_PREFIX}` (and not `app.kubernetes.io/managed-by`)"
                    ),
                });
            }
        }
    }
    errs
}

/// `inheritSecurityContextFrom.pvcConsumer` derives the mover identity from a **backup
/// source** PVC's consumer; a kind that has no backup source (Restore, Maintenance) must
/// reject it at admission rather than fail at runtime. `field_prefix` names the owning kind
/// (e.g. `"restore"`/`"maintenance"`), `instead` is the kind-appropriate remedy.
pub(crate) fn forbid_pvc_consumer(
    mover: &MoverSpec,
    field_prefix: &str,
    instead: &str,
) -> ValidationResult {
    if matches!(
        mover.inherit_security_context_from,
        Some(crate::common::InheritSecurityContextFrom::PvcConsumer(_))
    ) {
        return Err(ValidationError::InvalidFieldValue {
            field: format!("{field_prefix}.mover.inheritSecurityContextFrom.pvcConsumer"),
            reason: format!(
                "is only valid for a backup source (there is no source PVC here). {instead}"
            ),
        });
    }
    Ok(())
}

/// `inheritSecurityContextFrom.snapshot` reproduces the identity RECORDED on a backup
/// (`Snapshot.status.recorded`), so it only makes sense where a snapshot is being consumed —
/// a `Restore`. A backup's identity comes from the live workload and maintenance touches no
/// snapshot at all, so those kinds reject the variant at admission rather than fail (or,
/// worse, silently no-op) at runtime. `field_prefix` names the owning kind (e.g.
/// `"snapshotPolicy"`/`"maintenance"`), `reason` is the kind-appropriate what/why/fix.
pub(crate) fn forbid_snapshot_inherit(
    mover: &MoverSpec,
    field_prefix: &str,
    reason: &str,
) -> ValidationResult {
    if matches!(
        mover.inherit_security_context_from,
        Some(crate::common::InheritSecurityContextFrom::Snapshot(_))
    ) {
        return Err(ValidationError::InvalidFieldValue {
            field: format!("{field_prefix}.mover.inheritSecurityContextFrom.snapshot"),
            reason: reason.to_string(),
        });
    }
    Ok(())
}

/// Reject `inheritSecurityContextFrom` **entirely**, for a kind whose reconciler never resolves
/// it. Stronger than [`forbid_pvc_consumer`]: that rejects one variant on a kind that *does*
/// honor the other, this rejects the whole field on a kind that honors none of it.
///
/// Accepting a field and then ignoring it is the failure mode this repo exists to design out —
/// the manifest says the mover runs as the workload, the mover runs as something else, and
/// nothing says otherwise. If a kind cannot honor it, admission must say so.
pub(crate) fn forbid_inherit(
    mover: &MoverSpec,
    field_prefix: &str,
    reason: &str,
) -> ValidationResult {
    if mover.inherit_security_context_from.is_some() {
        return Err(ValidationError::InvalidFieldValue {
            field: format!("{field_prefix}.mover.inheritSecurityContextFrom"),
            reason: reason.to_string(),
        });
    }
    Ok(())
}
