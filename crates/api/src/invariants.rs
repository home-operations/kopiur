//! Security-context invariants for the resolved mover pod.
//!
//! The mover's effective container + pod security contexts are produced by the field-wise
//! merge `hardened ⊂ moverDefaults ⊂ recipe`/`inheritSecurityContextFrom`
//! ([`crate::common::resolve_mover`]). Because each field is taken from whichever layer set
//! it, the merge can assemble a *combination* no single layer intended — and some such
//! combinations are rejected by the kubelet or the API server. A rejected pod never reaches
//! a terminal phase, so the Job's `backoffLimit` never trips and only the (long, hours-scale)
//! `activeDeadlineSeconds` would ever stop it: the mover hangs, hammering the API, exactly
//! the production failure that motivated this module.
//!
//! This is the single place that normalizes a resolved `(SecurityContext,
//! PodSecurityContext)` pair into a spec the kubelet/apiserver always accept. Each invariant
//! is a small, pure, individually-tested function; [`enforce_security_context_invariants`]
//! composes them. Normalization only ever *relaxes a self-contradiction into the intent the
//! merge clearly expressed* (e.g. an inherited root UID means "run as root") — it never
//! grants privilege the layers didn't ask for, and elevated results are still caught by the
//! privileged-mover gate ([`crate::common::requires_privilege_resolved`]).
//!
//! Adding a new invariant: write a `fn(SecurityContext[, PodSecurityContext]) -> …` that is
//! idempotent (applying it twice equals applying it once) and a no-op on already-valid
//! input, chain it in [`enforce_security_context_invariants`], and add a focused test plus a
//! case to the `all_invariants_are_idempotent` test.

use k8s_openapi::api::core::v1::{PodSecurityContext, SecurityContext};

/// Capability whose presence in `capabilities.add` is, like `privileged: true`, incompatible
/// with `allowPrivilegeEscalation: false` (API-server validation).
const CAP_SYS_ADMIN: &str = "CAP_SYS_ADMIN";

/// Enforce every security-context invariant on a fully-resolved mover `(container, pod)`
/// context pair, returning a kubelet/apiserver-valid pair. Pure; the composition order is
/// irrelevant because the invariants touch disjoint fields. Idempotent.
pub fn enforce_security_context_invariants(
    sc: SecurityContext,
    psc: Option<PodSecurityContext>,
) -> (SecurityContext, Option<PodSecurityContext>) {
    // INV-1: a root effective UID is incompatible with `runAsNonRoot: true`.
    let (sc, psc) = root_uid_excludes_run_as_non_root(sc, psc);
    // INV-2: a privileged / CAP_SYS_ADMIN container is incompatible with
    // `allowPrivilegeEscalation: false`.
    let sc = privileged_excludes_no_privilege_escalation(sc);
    (sc, psc)
}

/// **INV-1 — `runAsUser == 0` ⟹ `runAsNonRoot != true`.**
///
/// The kubelet rejects a container whose effective `runAsUser` is `0` while `runAsNonRoot`
/// is `true` (*"container's runAsUser breaks non-root policy"*) and parks it in
/// `CreateContainerConfigError`. This is produced when `inheritSecurityContextFrom` copies
/// `runAsUser: 0` off a **root** workload while the hardened base
/// ([`crate::common::hardened_security_context`]) still carries `runAsNonRoot: true`.
///
/// The effective UID follows kubelet precedence (`container.runAsUser ?? pod.runAsUser`), so
/// a pod-level root UID also clears the container's `runAsNonRoot: true`. We flip
/// `Some(true)` → `Some(false)` (not `None`) so the resulting root mover is *explicitly*
/// root and is still recognized as elevated by the privileged-mover gate.
fn root_uid_excludes_run_as_non_root(
    mut sc: SecurityContext,
    psc: Option<PodSecurityContext>,
) -> (SecurityContext, Option<PodSecurityContext>) {
    // Effective UID follows kubelet precedence (`container.runAsUser ?? pod.runAsUser`);
    // share the single definition with `secctx_compat` so the two never fork.
    let effective_run_as_user = crate::common::effective_run_as_user(Some(&sc), psc.as_ref());
    if effective_run_as_user != Some(0) {
        return (sc, psc);
    }
    if sc.run_as_non_root == Some(true) {
        sc.run_as_non_root = Some(false);
    }
    let psc = psc.map(|mut p| {
        if p.run_as_non_root == Some(true) {
            p.run_as_non_root = Some(false);
        }
        p
    });
    (sc, psc)
}

/// **INV-2 — `privileged: true` (or `capabilities.add: [CAP_SYS_ADMIN]`) ⟹
/// `allowPrivilegeEscalation != false`.**
///
/// The API server rejects a container that sets `allowPrivilegeEscalation: false` together
/// with `privileged: true` or an added `CAP_SYS_ADMIN` (*"cannot set
/// `allowPrivilegeEscalation` to false and `privileged` to true"*) — the Job's pod template
/// is invalid, so no pod is ever created and the run hangs. This is produced when a workload
/// or `moverDefaults` requests privilege while the hardened base
/// ([`crate::common::hardened_security_context`]) still carries
/// `allowPrivilegeEscalation: false`.
///
/// Privilege already implies escalation, so we clear the contradictory `Some(false)` →
/// `Some(true)`, matching the privilege the layers asked for. The result is still caught by
/// the privileged-mover gate.
fn privileged_excludes_no_privilege_escalation(mut sc: SecurityContext) -> SecurityContext {
    let demands_escalation = sc.privileged == Some(true)
        || sc
            .capabilities
            .as_ref()
            .and_then(|c| c.add.as_ref())
            .is_some_and(|add| add.iter().any(|c| c == CAP_SYS_ADMIN));
    if demands_escalation && sc.allow_privilege_escalation == Some(false) {
        sc.allow_privilege_escalation = Some(true);
    }
    sc
}

#[cfg(test)]
mod tests;
