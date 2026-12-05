//! [`resolve_mover`] fed from a CR's whole `spec.mover` ([`MoverSpec`]) instead
//! of six hand-unpacked fields — the one place a reconciler turns
//! `(moverDefaults, spec.mover)` into a [`ResolvedMover`].
//!
//! Two shapes, because callers differ only in where the recipe's security
//! context comes from:
//! - [`resolve_mover_spec`]: the spec's OWN `securityContext`/`podSecurityContext`
//!   (replication, verification — no workload inheritance).
//! - [`resolve_mover_spec_with_contexts`]: an already-resolved EFFECTIVE pair
//!   (explicit overlaid on `inheritSecurityContextFrom`; backup, restore,
//!   maintenance). The spec still supplies resources/cache/TTL/placement.

use k8s_openapi::api::core::v1::{PodSecurityContext, SecurityContext};

use super::{MoverDefaults, MoverSpec, ResolvedMover, resolve_mover};

/// [`resolve_mover`] with the recipe layer read wholly from `spec`: its own
/// container/pod security context, resources, cache, `ttlSecondsAfterFinished`
/// and placement (`nodeSelector`/`tolerations`/`affinity`). `None` means the CR sets no `mover` block, so only
/// the hardened base and `moverDefaults` apply.
///
/// ```
/// use kopiur_api::common::{MoverSpec, resolve_mover, resolve_mover_spec};
///
/// let spec = MoverSpec { ttl_seconds_after_finished: Some(60), ..Default::default() };
/// assert_eq!(
///     resolve_mover_spec(None, Some(&spec)),
///     resolve_mover(None, None, None, None, None, Some(60)),
/// );
/// ```
pub fn resolve_mover_spec(
    defaults: Option<&MoverDefaults>,
    spec: Option<&MoverSpec>,
) -> ResolvedMover {
    resolve_mover_spec_with_contexts(
        defaults,
        spec,
        spec.and_then(|m| m.security_context.as_ref()),
        spec.and_then(|m| m.pod_security_context.as_ref()),
    )
}

/// [`resolve_mover`] with the recipe's EFFECTIVE container/pod context passed
/// explicitly (`sc`/`psc` — the caller's resolution of the explicit
/// `spec.mover` contexts overlaid on any `inheritSecurityContextFrom`
/// inheritance), and resources/cache/`ttlSecondsAfterFinished` from `spec`, with
/// the spec's placement overlaid by [`ResolvedMover::with_placement`].
/// The spec's own `securityContext`/`podSecurityContext` are NOT read here:
/// they are already folded into `sc`/`psc`.
pub fn resolve_mover_spec_with_contexts(
    defaults: Option<&MoverDefaults>,
    spec: Option<&MoverSpec>,
    sc: Option<&SecurityContext>,
    psc: Option<&PodSecurityContext>,
) -> ResolvedMover {
    resolve_mover(
        defaults,
        sc,
        psc,
        spec.and_then(|m| m.resources.as_ref()),
        spec.and_then(|m| m.cache.as_ref()),
        spec.and_then(|m| m.ttl_seconds_after_finished),
    )
    .with_placement(spec)
}

impl ResolvedMover {
    /// Overlay a recipe's placement onto this resolved mover. Each of
    /// `nodeSelector`, `tolerations` and `affinity` that `spec` sets replaces the
    /// `moverDefaults` value as a whole; an unset one keeps it. Whole-value, so a
    /// recipe can say exactly where its mover goes without inheriting selector keys
    /// or tolerations it never asked for. `None` (no `mover` block) is the identity.
    ///
    /// RWO co-location runs later, on the result: its node pin is AND-merged into
    /// this affinity and the holder pod's tolerations are added to these.
    ///
    /// ```
    /// use std::collections::BTreeMap;
    /// use kopiur_api::common::{MoverDefaults, MoverSpec, resolve_mover_spec};
    ///
    /// let zone = |z: &str| Some(BTreeMap::from([("zone".to_string(), z.to_string())]));
    /// let defaults = MoverDefaults { node_selector: zone("a"), ..Default::default() };
    /// let spec = MoverSpec { node_selector: zone("b"), ..Default::default() };
    /// assert_eq!(resolve_mover_spec(Some(&defaults), Some(&spec)).node_selector, zone("b"));
    /// assert_eq!(resolve_mover_spec(Some(&defaults), None).node_selector, zone("a"));
    /// ```
    pub fn with_placement(self, spec: Option<&MoverSpec>) -> Self {
        let Some(spec) = spec else {
            return self;
        };
        Self {
            node_selector: spec.node_selector.clone().or(self.node_selector),
            tolerations: spec.tolerations.clone().or(self.tolerations),
            affinity: spec.affinity.clone().or(self.affinity),
            ..self
        }
    }
}
