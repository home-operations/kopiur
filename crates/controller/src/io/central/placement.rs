//! Per-recipe mover placement under Central execution (#832).
//!
//! `nodeSelector` and `affinity` only NARROW where a pod may schedule, among
//! nodes it could already land on, so a recipe's are honored under Central as
//! anywhere else: the worst a recipe can do is leave its own mover
//! unschedulable. `tolerations` WIDEN it, onto tainted nodes (control plane,
//! dedicated pools) — and under Central the mover is a pod in the OPERATOR
//! namespace, carrying repository credentials. A workload namespace cannot
//! consent on the operator namespace's behalf (the same rule the
//! privileged-mover gate applies), so a recipe's non-empty `mover.tolerations`
//! is refused there, never silently dropped: the run stops with an actionable
//! message pointing at the `ClusterRepository`'s own `moverDefaults`, which
//! only its owner controls.

use kopiur_api::common::MoverSpec;

use crate::error::{Error, Result};

/// The refusal message when `spec` (the recipe's EFFECTIVE mover — for a
/// backup, `Snapshot.mover` over `SnapshotPolicy.mover`) asks for tolerations
/// on a mover that runs centrally in `central_ns`. `None` when nothing widens:
/// no tolerations, or an explicit `tolerations: []` (which only removes the
/// repository's). `what` names the recipe for the message
/// (`Restore \`ns/name\``).
pub fn central_recipe_tolerations_refusal(
    spec: Option<&MoverSpec>,
    what: &str,
    central_ns: &str,
) -> Option<String> {
    let tolerations = spec.and_then(|m| m.tolerations.as_ref())?;
    if tolerations.is_empty() {
        return None;
    }
    Some(format!(
        "{what} sets `mover.tolerations`, but its repository runs movers centrally \
         (`execution.mode: Central`), so the mover is a pod in the operator namespace \
         `{central_ns}`. Tolerations would let a namespace's recipe place that pod on tainted \
         nodes the operator namespace never chose, so Kopiur refuses rather than ignore them. \
         `mover.nodeSelector` and `mover.affinity` still apply. Fix: remove `mover.tolerations` \
         from the recipe, or ask the ClusterRepository's owner to set \
         `spec.moverDefaults.tolerations`"
    ))
}

/// [`central_recipe_tolerations_refusal`] as a structural error, for a run whose
/// mover site is central (`central_ns` = `Some`). In-namespace runs pass.
pub fn refuse_central_recipe_tolerations(
    spec: Option<&MoverSpec>,
    what: &str,
    central_ns: Option<&str>,
) -> Result<()> {
    match central_ns.and_then(|ns| central_recipe_tolerations_refusal(spec, what, ns)) {
        Some(msg) => Err(Error::Validation(msg)),
        None => Ok(()),
    }
}
