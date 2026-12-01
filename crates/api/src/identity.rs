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
//! stable is the fork guard (`ValidationError::IdentityWouldFork`/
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
//! next backup (guarded by [`ValidationError::RepositoryIdentityWouldFork`], see
//! the module intro above). A consumer's explicit [`Identity`] override **always
//! wins** over the expression.
//!
//! ### CEL environment
//!
//! Each expression returns a **string** and is evaluated against:
//! `namespace` (the consumer's namespace), `policyName` (the `SnapshotPolicy`'s
//! name), `labels` and `annotations` (its metadata maps), and `cluster`
//! ([`IdentityDefaults::cluster`], or `""` when unset — see [`identity_context`]).
//! Examples: `hostnameExpr: "namespace"`,
//! `usernameExpr: "namespace + '-' + policyName"`,
//! `"'team' in labels ? labels['team'] : namespace"`,
//! `"namespace + '.' + cluster"`. CEL is sandboxed (no I/O, no arbitrary code); a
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

use std::collections::BTreeMap;

use cel::{Context, Program, Value};

use crate::common::{Identity, IdentityDefaults, ResolvedIdentity};
use crate::error::{ValidationError, ValidationResult};

/// Maximum CEL expression length accepted at admission (the cost-budget surrogate;
/// `cel` 0.13 has no built-in cost API). 1 KiB is far beyond any real identity
/// expression and bounds parse/eval work on adversarial input.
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

/// Compile a CEL identity expression, enforcing the [`MAX_EXPR_LEN`] budget first.
/// Maps a parse failure to [`ValidationError::IdentityExprCompile`].
fn compile_expr(expr: &str) -> ValidationResult<Program> {
    if expr.len() > MAX_EXPR_LEN {
        return Err(ValidationError::IdentityExprCompile {
            expr: expr.to_string(),
            reason: format!(
                "expression is {} bytes; the maximum is {MAX_EXPR_LEN}",
                expr.len()
            ),
        });
    }
    let aliased = alias_namespace_ident(expr);
    Program::compile(&aliased).map_err(|e| ValidationError::IdentityExprCompile {
        expr: expr.to_string(),
        reason: restore_source(&e.to_string(), expr, &aliased),
    })
}

/// The name the `namespace` variable is actually bound under.
///
/// `namespace` is a CEL reserved word: the spec reserves it, and from `cel`
/// 0.14.5 the parser enforces that (as cel-go always has) — `namespace` alone is
/// a parse error. But it is also this API's documented, longest-standing
/// variable, in every example and in live `identityDefaults`; refusing it would
/// break each of those expressions on upgrade, and with them every backup that
/// resolves its identity through one. So it keeps working: before compiling,
/// [`alias_namespace_ident`] rewrites the bare identifier to this name, which is
/// what [`identity_context`] binds.
///
/// Exactly as long as `namespace`, so the rewritten source lines up with the
/// user's column for column: a `cel` error's `line:col` and `^` caret stay
/// true, and [`restore_source`] can map its quoted source back exactly.
const NAMESPACE_ALIAS: &str = "__nsvar__";
const _: () = assert!(NAMESPACE_ALIAS.len() == "namespace".len());

/// Rewrite every bare `namespace` identifier in `expr` to [`NAMESPACE_ALIAS`].
///
/// Token-aware, so only a variable reference changes: string and bytes literals
/// (every quoting and prefix form), `//` comments, and field selectors
/// (`labels.namespace` — the spec permits reserved words there) are copied
/// through untouched. Anything this scan does not understand is copied through
/// too, leaving the parser to report it against the user's own text.
fn alias_namespace_ident(expr: &str) -> String {
    let b = expr.as_bytes();
    let mut out = String::with_capacity(expr.len());
    let mut i = 0;
    // Whether the last significant token was `.`, i.e. an identifier here is a
    // field selector rather than a variable.
    let mut after_dot = false;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            let end = expr[i..].find('\n').map_or(b.len(), |n| i + n);
            out.push_str(&expr[i..end]);
            i = end;
        } else if c == b'"' || c == b'\'' {
            let end = string_end(b, i, false);
            out.push_str(&expr[i..end]);
            i = end;
            after_dot = false;
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let word = &expr[start..i];
            let is_prefix = word.len() <= 2 && word.bytes().all(|p| b"rRbB".contains(&p));
            if is_prefix && matches!(b.get(i), Some(b'"' | b'\'')) {
                // A string prefix: `r'…'`, `b"…"`, `rb'''…'''`. Raw strings take
                // no escapes.
                let raw = word.bytes().any(|p| p == b'r' || p == b'R');
                let end = string_end(b, i, raw);
                out.push_str(&expr[start..end]);
                i = end;
            } else if word == "namespace" && !after_dot {
                out.push_str(NAMESPACE_ALIAS);
            } else {
                out.push_str(word);
            }
            after_dot = false;
        } else if c.is_ascii_digit() {
            // A number (`42`, `0xFF`, `3u`, `1e9`): its letters are not identifiers.
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push_str(&expr[start..i]);
            after_dot = false;
        } else {
            let ch = expr[i..].chars().next().unwrap_or_default();
            if !ch.is_whitespace() {
                after_dot = ch == '.';
            }
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Index just past the string literal whose opening quote is at `open`, handling
/// `'`/`"` and their tripled forms. An unterminated literal runs to the end.
fn string_end(b: &[u8], open: usize, raw: bool) -> usize {
    let q = b[open];
    let triple = b.get(open + 1) == Some(&q) && b.get(open + 2) == Some(&q);
    let mut i = open + if triple { 3 } else { 1 };
    while i < b.len() {
        if b[i] == b'\\' && !raw {
            i += 2;
        } else if triple {
            if b[i] == q && b.get(i + 1) == Some(&q) && b.get(i + 2) == Some(&q) {
                return i + 3;
            }
            i += 1;
        } else if b[i] == q {
            return i + 1;
        } else {
            i += 1;
        }
    }
    b.len()
}

/// Show a `cel` error against the source the user wrote rather than the
/// [`alias_namespace_ident`] rewrite it parsed.
///
/// `cel` reports each error as `ERROR: <input>:LINE:COL: …` followed by
/// `| <source line LINE>` and a caret line. Only that quoted line is restored,
/// and only when it is exactly the rewritten line LINE: nothing is searched
/// for, so no other text in the message — a user's own `'__nsvar__'` literal,
/// another error's quote — can be touched. The rewrite never adds or removes a
/// line, and the alias is the length of `namespace`, so LINE:COL and the caret
/// need no adjusting. Anything not in that shape is passed through unchanged.
fn restore_source(message: &str, original: &str, aliased: &str) -> String {
    let original: Vec<&str> = original.lines().collect();
    let aliased: Vec<&str> = aliased.lines().collect();
    let mut line = None;
    message
        .split('\n')
        .map(|m| {
            if let Some(n) = error_line(m) {
                line = Some(n);
            } else if let (Some(quoted), Some(n)) = (m.strip_prefix("| "), line.take()) {
                let idx = n.wrapping_sub(1);
                if aliased.get(idx) == Some(&quoted)
                    && let Some(o) = original.get(idx)
                {
                    return format!("| {o}");
                }
            }
            m.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The 1-based LINE of a `cel` `ERROR: <input>:LINE:COL: …` header line.
fn error_line(m: &str) -> Option<usize> {
    let rest = m.strip_prefix("ERROR: <input>:")?;
    rest.split(':').next()?.parse().ok()
}

/// Build the CEL evaluation context for identity expressions: `namespace`,
/// `policyName`, `labels`, `annotations`, `cluster`. `cluster` is **always**
/// declared (so an expression referencing it never hits an undeclared-variable
/// error), taking `inputs.defaults.and_then(|d| d.cluster.as_deref())` or `""`
/// when the consumer's repository has no `identityDefaults.cluster` set (bare
/// single-cluster deployments never see a `cluster` variable value).
fn identity_context<'a>(inputs: &IdentityInputs<'_>) -> Context<'a> {
    let mut ctx = Context::default();
    // `add_variable` only errors if a value cannot serialize; these are
    // `&str`/`BTreeMap<String,String>`, which always serialize.
    let empty = BTreeMap::<String, String>::new();
    // Bound under its alias: `namespace` itself cannot be referenced in CEL.
    let _ = ctx.add_variable(NAMESPACE_ALIAS, inputs.namespace);
    let _ = ctx.add_variable("policyName", inputs.object_name);
    let _ = ctx.add_variable("labels", inputs.labels.unwrap_or(&empty));
    let _ = ctx.add_variable("annotations", inputs.annotations.unwrap_or(&empty));
    let cluster = inputs
        .defaults
        .and_then(|d| d.cluster.as_deref())
        .unwrap_or("");
    let _ = ctx.add_variable("cluster", cluster);
    ctx
}

/// Evaluate a compiled identity [`Program`] against `inputs`, requiring a string
/// result. Maps evaluation failure to [`ValidationError::IdentityExprEval`] and a
/// non-string result to [`ValidationError::IdentityExprType`].
fn eval_expr(
    expr: &str,
    program: &Program,
    inputs: &IdentityInputs<'_>,
) -> ValidationResult<String> {
    let ctx = identity_context(inputs);
    match program.execute(&ctx) {
        Ok(Value::String(s)) => Ok(s.to_string()),
        Ok(other) => Err(ValidationError::IdentityExprType {
            expr: expr.to_string(),
            got: other.type_of().to_string(),
        }),
        Err(e) => Err(ValidationError::IdentityExprEval {
            expr: expr.to_string(),
            reason: restore_source(&e.to_string(), expr, &alias_namespace_ident(expr)),
        }),
    }
}

/// Compile + evaluate an identity expression in one step.
fn render_expr(expr: &str, inputs: &IdentityInputs<'_>) -> ValidationResult<String> {
    let program = compile_expr(expr)?;
    eval_expr(expr, &program, inputs)
}

/// Validate a `Repository`/`ClusterRepository` `identityDefaults` CEL expression
/// at admission (ADR-0004 §5): it must compile, and — because CEL reports an
/// out-of-scope variable only at *evaluation* time — it must also evaluate
/// against a representative context without referencing an undeclared variable.
/// A non-string result is rejected. Missing *map keys* (e.g. `labels['env']`
/// when the trial data lacks `env`) are tolerated: they are data-dependent, not
/// a structural error.
pub fn validate_identity_expr(expr: &str) -> ValidationResult {
    let program = compile_expr(expr)?;
    // Representative trial context: non-empty maps so `'k' in labels`-style guards
    // behave, plus placeholder scalars. `cluster` gets a non-empty placeholder too
    // (rather than the "unset" empty string [`identity_context`] would otherwise
    // supply) so an expression referencing it — e.g. `namespace + '.' + cluster` —
    // trial-evaluates the same way regardless of whether *this particular*
    // repository happens to set `identityDefaults.cluster`.
    let labels = BTreeMap::from([("app".to_string(), "trial".to_string())]);
    let annotations = BTreeMap::from([("note".to_string(), "trial".to_string())]);
    let trial_defaults = IdentityDefaults {
        cluster: Some("trial-cluster".to_string()),
        hostname_expr: None,
        username_expr: None,
    };
    let inputs = IdentityInputs {
        object_name: "policy",
        namespace: "namespace",
        overrides: None,
        defaults: Some(&trial_defaults),
        labels: Some(&labels),
        annotations: Some(&annotations),
        source_path: None,
    };
    let ctx = identity_context(&inputs);
    match program.execute(&ctx) {
        Ok(Value::String(_)) => Ok(()),
        Ok(other) => Err(ValidationError::IdentityExprType {
            expr: expr.to_string(),
            got: other.type_of().to_string(),
        }),
        // An undeclared-variable reference (a typo / out-of-scope var) is a hard
        // rejection. Other runtime errors (e.g. NoSuchKey on a label the trial data
        // lacks) are data-dependent and tolerated — the real object may supply them.
        Err(cel::ExecutionError::UndeclaredReference(name)) => {
            Err(ValidationError::IdentityExprEval {
                expr: expr.to_string(),
                reason: format!("undeclared reference to '{name}'"),
            })
        }
        Err(_) => Ok(()),
    }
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
/// [`ValidationError::IdentityExprCompile`]/`IdentityExprEval`/`IdentityExprType` if a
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

/// Classification of a snapshot identity hostname relative to THIS cluster.
/// Kubernetes namespace names cannot contain `.`, so the FIRST `.` unambiguously
/// ends the namespace part of a `<namespace>.<cluster>` hostname. Total: with no
/// cluster identity every hostname is `Bare`; an empty namespace part (".east")
/// or empty suffix ("ns.") also classifies `Bare` (never a panic, never an
/// invalid empty namespace). Suffix comparison is case-sensitive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostClass<'a> {
    /// No dot (or cluster mode off): the legacy `hostname == namespace` form.
    Bare {
        /// The hostname verbatim (there is no separate suffix to strip).
        namespace: &'a str,
    },
    /// `<namespace>.<suffix>` where suffix == this cluster: written by us.
    OwnCluster {
        /// The part of the hostname before the first `.`.
        namespace: &'a str,
    },
    /// `<namespace>.<suffix>` with a different suffix: another cluster's.
    ForeignCluster {
        /// Everything after the first `.` (may itself contain further dots).
        suffix: &'a str,
    },
}

/// Classify a kopia identity `hostname` against `my_cluster`
/// ([`IdentityDefaults::cluster`], resolved from the consuming repository), so a
/// reader (retention pruning, discovered-`Snapshot` placement) can tell whether a
/// hostname it sees was written by this cluster, another cluster sharing the same
/// repository, or predates cluster identity entirely.
///
/// Total and pure — never panics, never fabricates an empty namespace:
/// - `my_cluster` is `None` or `""` (no cluster identity configured): always
///   [`HostClass::Bare`].
/// - No `.` in `hostname`: [`HostClass::Bare`].
/// - The part before the first `.` is empty (e.g. `".east"`), or the part after
///   is empty (e.g. `"ns."`): [`HostClass::Bare`] with the **whole** hostname as
///   `namespace` — these aren't well-formed `<namespace>.<cluster>` hostnames, so
///   classification declines to guess which part is which.
/// - The suffix (everything after the first `.`) exactly equals `my_cluster`:
///   [`HostClass::OwnCluster`].
/// - Otherwise: [`HostClass::ForeignCluster`] — note `"ns.east.x"` under cluster
///   `"east"` is `ForeignCluster { suffix: "east.x" }`, not `OwnCluster`; only an
///   **exact** suffix match is ours.
///
/// ```
/// use kopiur_api::identity::{HostClass, classify_hostname};
///
/// assert_eq!(
///     classify_hostname("billing.east", Some("east")),
///     HostClass::OwnCluster { namespace: "billing" }
/// );
/// assert_eq!(
///     classify_hostname("billing.west", Some("east")),
///     HostClass::ForeignCluster { suffix: "west" }
/// );
/// // No cluster identity configured => every hostname reads as legacy/bare.
/// assert_eq!(
///     classify_hostname("billing.east", None),
///     HostClass::Bare { namespace: "billing.east" }
/// );
/// ```
pub fn classify_hostname<'a>(hostname: &'a str, my_cluster: Option<&str>) -> HostClass<'a> {
    let my_cluster = match my_cluster {
        Some(c) if !c.is_empty() => c,
        _ => {
            return HostClass::Bare {
                namespace: hostname,
            };
        }
    };
    match hostname.split_once('.') {
        None => HostClass::Bare {
            namespace: hostname,
        },
        Some((namespace, suffix)) if namespace.is_empty() || suffix.is_empty() => HostClass::Bare {
            namespace: hostname,
        },
        Some((namespace, suffix)) if suffix == my_cluster => HostClass::OwnCluster { namespace },
        Some((_, suffix)) => HostClass::ForeignCluster { suffix },
    }
}

#[cfg(test)]
mod tests;
