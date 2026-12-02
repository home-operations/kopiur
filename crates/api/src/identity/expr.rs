//! The CEL half of identity resolution: compiling, aliasing, evaluating, and
//! admission-validating `identityDefaults` `*Expr` expressions.

use std::collections::BTreeMap;

use cel::{Context, Program, Value};

use super::{IdentityInputs, MAX_EXPR_LEN};
use crate::common::IdentityDefaults;
use crate::error::{IdentityError, ValidationError, ValidationResult};

/// Compile a CEL identity expression, enforcing the [`MAX_EXPR_LEN`] budget first.
/// Maps a parse failure to [`IdentityError::IdentityExprCompile`](crate::error::IdentityError::IdentityExprCompile).
fn compile_expr(expr: &str) -> ValidationResult<Program> {
    if expr.len() > MAX_EXPR_LEN {
        return Err(IdentityError::IdentityExprCompile {
            expr: expr.to_string(),
            reason: format!(
                "expression is {} bytes; the maximum is {MAX_EXPR_LEN}",
                expr.len()
            ),
        }
        .into());
    }
    let aliased = alias_namespace_ident(expr);
    Program::compile(&aliased).map_err(|e| {
        ValidationError::Identity(IdentityError::IdentityExprCompile {
            expr: expr.to_string(),
            reason: restore_source(&e.to_string(), expr, &aliased),
        })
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
pub(super) const NAMESPACE_ALIAS: &str = "__nsvar__";
const _: () = assert!(NAMESPACE_ALIAS.len() == "namespace".len());

/// Rewrite every bare `namespace` identifier in `expr` to [`NAMESPACE_ALIAS`].
///
/// Token-aware, so only a variable reference changes: string and bytes literals
/// (every quoting and prefix form), `//` comments, and field selectors
/// (`labels.namespace` — the spec permits reserved words there) are copied
/// through untouched. Anything this scan does not understand is copied through
/// too, leaving the parser to report it against the user's own text.
pub(super) fn alias_namespace_ident(expr: &str) -> String {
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
pub(super) fn restore_source(message: &str, original: &str, aliased: &str) -> String {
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
pub(super) fn identity_context<'a>(inputs: &IdentityInputs<'_>) -> Context<'a> {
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
/// result. Maps evaluation failure to [`IdentityError::IdentityExprEval`](crate::error::IdentityError::IdentityExprEval) and a
/// non-string result to [`IdentityError::IdentityExprType`](crate::error::IdentityError::IdentityExprType).
fn eval_expr(
    expr: &str,
    program: &Program,
    inputs: &IdentityInputs<'_>,
) -> ValidationResult<String> {
    let ctx = identity_context(inputs);
    match program.execute(&ctx) {
        Ok(Value::String(s)) => Ok(s.to_string()),
        Ok(other) => Err(IdentityError::IdentityExprType {
            expr: expr.to_string(),
            got: other.type_of().to_string(),
        }
        .into()),
        Err(e) => Err(IdentityError::IdentityExprEval {
            expr: expr.to_string(),
            reason: restore_source(&e.to_string(), expr, &alias_namespace_ident(expr)),
        }
        .into()),
    }
}

/// Compile + evaluate an identity expression in one step.
pub(super) fn render_expr(expr: &str, inputs: &IdentityInputs<'_>) -> ValidationResult<String> {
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
        Ok(other) => Err(IdentityError::IdentityExprType {
            expr: expr.to_string(),
            got: other.type_of().to_string(),
        }
        .into()),
        // An undeclared-variable reference (a typo / out-of-scope var) is a hard
        // rejection. Other runtime errors (e.g. NoSuchKey on a label the trial data
        // lacks) are data-dependent and tolerated — the real object may supply them.
        Err(cel::ExecutionError::UndeclaredReference(name)) => {
            Err(IdentityError::IdentityExprEval {
                expr: expr.to_string(),
                reason: format!("undeclared reference to '{name}'"),
            }
            .into())
        }
        Err(_) => Ok(()),
    }
}
