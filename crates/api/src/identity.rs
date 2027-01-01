//! Kopia identity resolution (ADR §4.2).
//!
//! Kopia records every snapshot under `username@hostname:sourcePath`. Kopiur makes
//! that identity an explicit, overridable part of the API rather than an accident
//! of `metadata.name`/`metadata.namespace` (ADR §2.2 principle 9). This module is
//! the single place the defaulting + templating rules live. The webhook calls it
//! at admission (so a bad expression/component is rejected on `kubectl apply`) and
//! the controller calls it again on every reconcile, resolving from the LIVE
//! `SnapshotPolicy.spec.identity` and the LIVE referenced repository's
//! `identityDefaults` — **not** a value pinned once and frozen. `status.resolved.identity`
//! mirrors the most recent resolution for observability; it is not the source of
//! truth a later run reads back. What actually keeps an already-snapshotted policy
//! stable is the fork guard (`IdentityError::IdentityWouldFork`/
//! `RepositoryIdentityWouldFork`): an edit that would change the resolved identity
//! on a policy (or repository) with existing history is rejected at admission
//! unless acknowledged with the `allow-identity-change` annotation.
//!
//! ## Defaults (ADR §4.2)
//! - `username` ← `SnapshotPolicy.metadata.name`
//! - `hostname` ← namespace
//! - `sourcePath` ← `/pvc/<pvcName>`
//!
//! ## Repository/ClusterRepository identity expressions (CEL)
//!
//! A [`crate::common::IdentityDefaults`] (`Repository.spec.identityDefaults` or
//! `ClusterRepository.spec.identityDefaults`) supplies `hostnameExpr`/
//! `usernameExpr`, **CEL** expressions ([`cel`]) validated (compiled + trial-evaluated
//! via [`validate_identity_expr`]) at admission, then actually rendered against the
//! LIVE consumer + LIVE repository on every reconcile (ADR-0004 §5) — so editing
//! `identityDefaults` re-renders every consumer that resolves through it on its
//! next backup (guarded by [`IdentityError::RepositoryIdentityWouldFork`](crate::error::IdentityError::RepositoryIdentityWouldFork), see
//! the module intro above). A consumer's explicit [`Identity`] override **always
//! wins** over the expression.
//!
//! ### CEL environment
//!
//! Each expression returns a **string** and is evaluated against: `namespace` (the
//! consumer's namespace), `policyName` (the `SnapshotPolicy`'s name), `labels` and
//! `annotations` (its metadata maps), and `cluster` ([`IdentityDefaults::cluster`],
//! or `""` when unset — see [`identity_context`]). Examples: `hostnameExpr: "namespace"`,
//! `usernameExpr: "namespace + '-' + policyName"`, `"namespace + '.' + cluster"`,
//! `"'team' in labels ? labels['team'] : namespace"`. CEL is sandboxed (no I/O, no arbitrary code); a
//! syntax error or out-of-scope variable is rejected at `kubectl apply` via
//! [`validate_identity_expr`], and a non-string result is a typed error.
//! Expressions are length-capped ([`MAX_EXPR_LEN`]) as the cost-budget surrogate.
//!
//! ### Multi-cluster hostname default
//!
//! When a repository's [`IdentityDefaults::cluster`] is set, the default
//! (no override, no `hostnameExpr`) kopia identity hostname becomes
//! `<namespace>.<cluster>` instead of bare `<namespace>`, so N clusters sharing one
//! repository never collide on a same-named namespace. [`classify_hostname`]
//! recovers the namespace/cluster split on the read path (retention, discovered
//! `Snapshot` placement).
//!
//! ### Policy-side and recorded identities
//!
//! What this module resolves is what a policy calls itself, and
//! `SnapshotPolicy.status.resolved` stores exactly that. kopia may record another
//! name: through a kopia server with `snapshotIdentity: Login`, every policy is
//! recorded under the login ([`RecordedIdentity`]).
//!
//! - Policies are compared with each other, and with what they called themselves
//!   before, by their own names. The mapping never merges two of them, so the
//!   collision and fork checks need nothing else.
//! - Anything handed to kopia, or compared with a listing, a `Snapshot` or a
//!   `Restore`, is the recorded name: [`RecordedLookup::for_policy`].
//! - A namespace or cluster is read from a recorded name only through
//!   [`policy_identity_of`].

use std::collections::BTreeMap;

use crate::common::{Identity, IdentityDefaults, ResolvedIdentity};
#[cfg(doc)]
use crate::error::ValidationError;
use crate::error::ValidationResult;

mod expr;
mod hostname;
mod policy;
mod recorded;

#[cfg(doc)]
use expr::identity_context;
use expr::render_expr;
pub use expr::validate_identity_expr;
#[cfg(test)]
use expr::{NAMESPACE_ALIAS, alias_namespace_ident, restore_source};
pub use hostname::{HostClass, classify_hostname};
pub use policy::resolve_policy_identity;
pub use recorded::{
    RecordedIdentity, RecordedLookup, SourcePath, decode_login_path, policy_identity_of,
};

/// Maximum CEL expression length accepted at admission: the cost-budget surrogate
/// (`cel` has no cost API); 1 KiB bounds parse/eval work on adversarial input.
pub const MAX_EXPR_LEN: usize = 1024;

/// Inputs to identity resolution. Grouped into a struct so call sites are readable
/// and future inputs slot in without churning the signature.
#[derive(Debug, Clone)]
pub struct IdentityInputs<'a> {
    /// The consumer object's `metadata.name` (default `username`; the `policyName`
    /// CEL variable).
    pub object_name: &'a str,
    /// The consumer object's namespace (default `hostname`; the `namespace` CEL
    /// variable).
    pub namespace: &'a str,
    /// Explicit overrides from `SnapshotPolicy.spec.identity`, if any.
    pub overrides: Option<&'a Identity>,
    /// The referenced repository's `spec.identityDefaults` — `Repository` or
    /// `ClusterRepository`, whichever the consumer targets. Carries the CEL
    /// `*Expr` pair (`hostnameExpr`/`usernameExpr`) AND `cluster`, the
    /// multi-cluster hostname-default suffix (see [`IdentityDefaults::cluster`]
    /// and the module's "Multi-cluster hostname default" section).
    pub defaults: Option<&'a IdentityDefaults>,
    /// The consumer's `metadata.labels`, exposed to CEL as `labels`.
    pub labels: Option<&'a BTreeMap<String, String>>,
    /// The consumer's `metadata.annotations`, exposed to CEL as `annotations`.
    pub annotations: Option<&'a BTreeMap<String, String>>,
    /// The kopia `sourcePath` to record, fully derived by the caller.
    ///
    /// Deliberately ONE field rather than the `pvc_name` / `default_source_path`
    /// / `source_path_override` triple it replaces. Those three invited every
    /// identity site to re-derive the path inline from a source's `pvc`/`nfs`,
    /// and five of them therefore resolved a pathless identity for a `stream`
    /// source while the backup side recorded `/stream/<fileName>` (#451). With
    /// only the answer accepted here, a caller MUST go through
    /// [`crate::expand::identity_source_path`] — the single derivation — so a new
    /// source kind cannot silently resolve the wrong path at some sites and the
    /// right one at others.
    ///
    /// `None` leaves `sourcePath` unset: kopia's identity-only
    /// `username@hostname` form, which matches any path. Used by surfaces that
    /// genuinely have no single source path (a maintenance identity, a selector
    /// policy with no fan-out pin, a zero-source legacy policy).
    pub source_path: Option<&'a str>,
}

/// Resolve a [`ResolvedIdentity`] from defaults, an optional `Repository`/
/// `ClusterRepository` identity expression set, and explicit consumer overrides
/// (ADR §4.2 / ADR-0004 §5).
///
/// Precedence per component: **explicit override, then expression, then default**.
/// For `hostname` specifically, the default step itself has two tiers: with
/// [`IdentityDefaults::cluster`] set, the default is `<namespace>.<cluster>`
/// (M1, multi-cluster shared repositories); otherwise it's the bare `namespace`
/// (ADR §4.2). So the full hostname chain, highest precedence first, is:
/// explicit override, `hostnameExpr`, `<namespace>.<cluster>` (cluster set),
/// `namespace`. `username` is unaffected — `cluster` is not part of its default.
/// Returns a
/// [`IdentityError::IdentityExprCompile`](crate::error::IdentityError::IdentityExprCompile)/`IdentityExprEval`/`IdentityExprType` if a
/// supplied expression fails (so the webhook rejects it at admission rather than
/// pinning garbage).
///
/// ```
/// use kopiur_api::{IdentityInputs, resolve_identity, identity_string};
///
/// // Bare defaults: username <- object name, hostname <- namespace,
/// // sourcePath <- /pvc/<pvcName> (ADR §4.2).
/// let inputs = IdentityInputs {
///     object_name: "postgres-data",
///     namespace: "billing",
///     overrides: None,
///     defaults: None,
///     labels: None,
///     annotations: None,
///     source_path: Some("/pvc/postgres-data"),
/// };
/// let id = resolve_identity(&inputs).unwrap();
/// assert_eq!(id.username, "postgres-data");
/// assert_eq!(id.hostname, "billing");
/// assert_eq!(id.source_path.as_deref(), Some("/pvc/postgres-data"));
/// assert_eq!(identity_string(&id), "postgres-data@billing:/pvc/postgres-data");
/// ```
pub fn resolve_identity(inputs: &IdentityInputs<'_>) -> ValidationResult<ResolvedIdentity> {
    let override_username = inputs.overrides.and_then(|o| o.username.as_deref());
    let override_hostname = inputs.overrides.and_then(|o| o.hostname.as_deref());

    let username = match override_username {
        Some(u) => u.to_string(),
        None => match inputs.defaults.and_then(|t| t.username_expr.as_deref()) {
            Some(expr) => render_expr(expr, inputs)?,
            None => inputs.object_name.to_string(),
        },
    };

    let hostname = match override_hostname {
        Some(h) => h.to_string(),
        None => match inputs.defaults.and_then(|t| t.hostname_expr.as_deref()) {
            Some(expr) => render_expr(expr, inputs)?,
            // No explicit expression: fall back to `<namespace>.<cluster>` when this
            // repository has a cluster identity configured (M1 — distinguishes
            // same-named namespaces across clusters sharing one repository), else the
            // plain namespace (ADR §4.2).
            None => match inputs.defaults.and_then(|d| d.cluster.as_deref()) {
                Some(cluster) => format!("{}.{cluster}", inputs.namespace),
                None => inputs.namespace.to_string(),
            },
        },
    };

    let source_path = inputs.source_path.map(String::from);

    // Shape-check the fully-resolved identity, regardless of where each component came
    // from (explicit override, CEL expression result, or the name/namespace/PVC
    // default). kopia parses `username@hostname:path` on the first `@`/`:` with no
    // escaping, so a component carrying a delimiter/whitespace/control char would
    // silently misparse or become un-findable. Rejecting here means the controller
    // never PINS a bad identity into status, and the webhook surfaces it at admission.
    crate::validate::validate_identity_component("resolved username", &username)?;
    crate::validate::validate_identity_component("resolved hostname", &hostname)?;
    if let Some(p) = &source_path {
        crate::validate::validate_source_path("resolved sourcePath", p)?;
    }

    Ok(ResolvedIdentity {
        username,
        hostname,
        source_path,
    })
}

/// Format a kopia identity string. With a source path: `username@hostname:path`;
/// without one: `username@hostname` (kopia's identity-only form, used for catalog
/// queries that aren't pinned to a path).
///
/// ```
/// use kopiur_api::{IdentityInputs, resolve_identity, identity_string};
///
/// // No PVC => no sourcePath => kopia's identity-only `username@hostname` form.
/// let inputs = IdentityInputs {
///     object_name: "cfg",
///     namespace: "ns",
///     overrides: None,
///     defaults: None,
///     labels: None,
///     annotations: None,
///     source_path: None,
/// };
/// let id = resolve_identity(&inputs).unwrap();
/// assert_eq!(id.source_path, None);
/// assert_eq!(identity_string(&id), "cfg@ns");
/// ```
pub fn identity_string(id: &ResolvedIdentity) -> String {
    match &id.source_path {
        Some(p) => format!("{}@{}:{}", id.username, id.hostname, p),
        None => format!("{}@{}", id.username, id.hostname),
    }
}

#[cfg(test)]
mod tests;
