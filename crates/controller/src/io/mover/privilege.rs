//! Elevated (root/privileged) movers: the namespace opt-in and attributing which
//! layer asked for elevation.

use kube::{Api, ResourceExt};

use crate::consts::PRIVILEGED_MOVERS_ANNOTATION;
use crate::error::{Error, Result};

/// Whether namespace `ns` has opted in to elevated (root/privileged) movers via the
/// [`PRIVILEGED_MOVERS_ANNOTATION`]. If the namespace cannot be read because the
/// operator lacks `namespaces get` (a namespaced-scope install, where the operator
/// is already confined to admin-chosen namespaces), the check fails **open** with a
/// warning rather than blocking every privileged mover.
pub async fn namespace_allows_privileged_movers(client: &kube::Client, ns: &str) -> Result<bool> {
    use k8s_openapi::api::core::v1::Namespace;
    let api: Api<Namespace> = Api::all(client.clone());
    match api.get(ns).await {
        Ok(namespace) => Ok(namespace
            .annotations()
            .get(PRIVILEGED_MOVERS_ANNOTATION)
            .is_some_and(|v| v == "true")),
        // Forbidden (no cluster-scoped namespaces:get, e.g. a namespaced install):
        // can't determine the opt-in, so don't block — the operator is already
        // scoped to admin-selected namespaces in that mode.
        Err(kube::Error::Api(e)) if e.code == 403 => {
            tracing::warn!(
                namespace = ns,
                "cannot read namespace to check the privileged-movers opt-in (no \
                 namespaces:get); allowing the privileged mover"
            );
            Ok(true)
        }
        Err(e) => Err(Error::Kube(e)),
    }
}

/// Which authored layer of the mover ladder
/// (`moverDefaults ⊂ inherited ⊂ recipe.mover ⊂ invocation.mover`) made the mover
/// elevated, so the privileged-mover refusal names the object that actually carries
/// the elevation.
///
/// #464 is why this exists. Once a per-run `Snapshot.spec.mover` became the common
/// source of elevation, a refusal that always named the `SnapshotPolicy` sent the
/// operator to a spec containing nothing elevated — so they reached for the only
/// other fix the message offered, `kubectl annotate namespace … privileged-movers`,
/// permanently granting EVERY future backup in that namespace the right to run
/// privileged in order to unblock one ad-hoc run.
///
/// An enum with an exhaustive `match` at the call site rather than a `&str`, so a
/// future layer cannot be added without every refusal deciding what it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElevationLayer {
    /// The invocation's own `spec.mover` — a per-run `Snapshot.spec.mover` (#464).
    Invocation,
    /// The recipe's `spec.mover` (`SnapshotPolicy`, `Restore`, `Maintenance`).
    Recipe,
    /// The repository's `spec.moverDefaults`.
    RepositoryDefaults,
    /// No single authored layer is elevated on its own: the elevation was inherited
    /// from a workload pod via `mover.inheritSecurityContextFrom`, or assembled
    /// across layers that are each benign alone. The recipe is then where to pin
    /// it, and the message says so without claiming the recipe carries it.
    Composed,
}

/// Attribute a refused elevation to the most specific authored layer that is
/// elevated **on its own**, invocation → recipe → repository defaults.
///
/// Pure, and advisory only: the gate still evaluates the MERGED mover, so this can
/// never widen or narrow what is refused — it only decides which object the message
/// tells the operator to edit.
pub fn attribute_elevation(
    invocation: bool,
    recipe: bool,
    repository_defaults: bool,
) -> ElevationLayer {
    if invocation {
        ElevationLayer::Invocation
    } else if recipe {
        ElevationLayer::Recipe
    } else if repository_defaults {
        ElevationLayer::RepositoryDefaults
    } else {
        ElevationLayer::Composed
    }
}

/// Whether a repository's `moverDefaults` is elevated **on its own** — the
/// `RepositoryDefaults` input to [`attribute_elevation`]. `moverDefaults` carries no
/// `privilegedMode` knob, so only the two security contexts can raise it.
pub fn mover_defaults_require_privilege(
    defaults: Option<&kopiur_api::common::MoverDefaults>,
) -> bool {
    defaults.is_some_and(|d| {
        kopiur_api::common::requires_privilege_resolved(
            d.security_context.as_ref(),
            d.pod_security_context.as_ref(),
            None,
        )
    })
}

/// The actionable message for a privileged mover refused in a namespace that has
/// not opted in (what / why / how-to-fix). Pure so the exact text is unit-asserted.
///
/// `kind`/`name` identify the object that CARRIES the elevation (see
/// [`attribute_elevation`]) and `field` the spec path inside it — `spec.mover` on an
/// invocation or recipe, `spec.moverDefaults` on a repository. Naming the merged
/// result's recipe regardless would point the operator at a spec with nothing
/// elevated in it, and the only other fix on offer is a permanent namespace-wide
/// grant. The spec-edit fix is therefore stated FIRST, and the annotation is labelled
/// for what it is.
pub fn privileged_mover_message(
    kind: &str,
    name: &str,
    field: &str,
    ns: &str,
    mover_sa: &str,
) -> String {
    format!(
        "the mover is privileged (e.g. `runAsUser: 0`, `privileged: true`, added capabilities, \
         or `privilegedMode`), but namespace `{ns}` has not opted in; anyone with access to \
         `{ns}` could reuse the `{mover_sa}` ServiceAccount at that privilege. The elevation \
         comes from {kind} `{name}` `{field}`. Fix: remove the elevated \
         securityContext/privilegedMode there, or, to allow it for every mover in namespace \
         `{ns}`, a cluster admin runs `kubectl annotate namespace {ns} \
         {PRIVILEGED_MOVERS_ANNOTATION}=true`."
    )
}
