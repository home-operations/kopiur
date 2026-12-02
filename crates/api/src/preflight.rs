//! Backup preflight: user-declared CEL preconditions a `Snapshot` must satisfy
//! before its mover Job is launched (the "stronger preflight" of
//! `docs/src/content/docs/repository-health.mdx`).
//!
//! This reuses the `cel`/`*Expr` foundation from [`crate::success_expr`] and
//! [`crate::identity`]: compile → execute → require a typed result, length-capped
//! as the cost-budget surrogate, out-of-scope variables rejected at admission. A
//! preflight check returns a **bool** over a live repository + maintenance
//! environment, evaluated by the controller at reconcile (unlike `successExpr`,
//! which the mover evaluates against a finished verify result).
//!
//! ## CEL environment
//!
//! Two maps, always present:
//!
//! - `repository` — `{ phase, ready, backendReachable, snapshotCount, indexBlobCount,
//!   sizeBytes, lastHealthyKnown, lastHealthyAgeSeconds, lastReverifyKnown,
//!   lastReverifyAgeSeconds }`.
//! - `maintenance` — `{ hasRun, lastSuccessAgeSeconds }`.
//!
//! ## Fail-closed sentinels
//!
//! Every `*AgeSeconds` / count is an integer; "never / unknown" is encoded as
//! [`i64::MAX`] (NOT `-1`). A naive freshness guard
//! `maintenance.lastSuccessAgeSeconds < 604800` then reads `i64::MAX < 604800 ==
//! false` and correctly **blocks** the backup when the value is unknown, instead of
//! silently passing (which a `-1` sentinel would do). The companion `*Known` /
//! `hasRun` booleans let an expression branch explicitly when it prefers to.

use cel::{Context, Program, Value};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{ExprError, ValidationResult};
use crate::identity::MAX_EXPR_LEN;

/// Sentinel for an unknown/never integer input, so a freshness guard fails closed.
pub const UNKNOWN_AGE: i64 = i64::MAX;

/// `SnapshotPolicy.spec.preflight` — named preconditions a backup run must satisfy
/// before the mover Job is created. Opt-in; absent ⇒ no preflight.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PreflightSpec {
    /// Checks that must **all** pass (AND) before the backup launches. An empty
    /// list is an inert no-op (symmetric with `verification` absent).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 50))]
    pub checks: Vec<PreflightCheck>,
    /// How long to hold a `Snapshot` in `Pending` while a check is unsatisfied
    /// before failing it (Go-style duration like `10m` or `1h`; default `10m`). A
    /// zero duration (`0`/`0s`) holds indefinitely (never fail on preflight).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
}

/// One named precondition: a CEL bool predicate over the preflight environment.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PreflightCheck {
    /// Stable identifier surfaced in the `Snapshot`'s status when this check blocks
    /// (e.g. `maintenance-fresh`). Unique within the policy.
    #[schemars(length(min = 1, max = 63))]
    pub name: String,
    /// CEL bool predicate; the backup proceeds only when this evaluates `true`.
    pub expr: String,
    /// Optional human message surfaced alongside the check name when it blocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// The full environment a preflight check evaluates against. A plain value struct
/// (no `kube`/`tokio`) — the controller gathers live repository + maintenance state
/// and fills it; the evaluator is pure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightInputs {
    /// `repository.phase` — the `Repository`/`ClusterRepository` status phase label.
    pub repository_phase: String,
    /// `repository.ready` — `phase == Ready`.
    pub repository_ready: bool,
    /// `repository.backendReachable` — the `BackendReachable` condition is `True`,
    /// or `true` when the condition is absent (the health probe is disabled, so
    /// there is no evidence the backend is down).
    pub backend_reachable: bool,
    /// `repository.snapshotCountKnown` — the snapshot count has been observed.
    pub snapshot_count_known: bool,
    /// `repository.snapshotCount` — `status.storageStats.snapshotCount`, [`UNKNOWN_AGE`] if unobserved.
    pub snapshot_count: i64,
    /// `repository.indexBlobCountKnown` — the index-blob count has been observed.
    pub index_blob_count_known: bool,
    /// `repository.indexBlobCount` — `status.storageStats.indexBlobCount`, [`UNKNOWN_AGE`] if unobserved.
    pub index_blob_count: i64,
    /// `repository.sizeBytesKnown` — the repository size has been observed.
    pub size_bytes_known: bool,
    /// `repository.sizeBytes` — `status.storageStats.totalSizeBytes`, [`UNKNOWN_AGE`] if unobserved.
    pub size_bytes: i64,
    /// `repository.lastHealthyKnown` — a successful health probe has been recorded.
    pub last_healthy_known: bool,
    /// `repository.lastHealthyAgeSeconds` — secs since `status.health.lastHealthyAt`, [`UNKNOWN_AGE`] if never.
    pub last_healthy_age_seconds: i64,
    /// `repository.lastReverifyKnown` — a reverify has been recorded.
    pub last_reverify_known: bool,
    /// `repository.lastReverifyAgeSeconds` — secs since `status.lastReverifyAt`, [`UNKNOWN_AGE`] if never.
    pub last_reverify_age_seconds: i64,
    /// `maintenance.hasRun` — the repo's `Maintenance` has a recorded successful run
    /// (scheduled or manual run-now).
    pub maintenance_has_run: bool,
    /// `maintenance.lastSuccessAgeSeconds` — secs since the most recent successful
    /// maintenance of any mode, [`UNKNOWN_AGE`] if never.
    pub maintenance_last_success_age_seconds: i64,
}

impl Default for PreflightInputs {
    fn default() -> Self {
        // The fail-closed default: nothing observed yet, so freshness guards block.
        Self {
            repository_phase: String::new(),
            repository_ready: false,
            backend_reachable: false,
            snapshot_count_known: false,
            snapshot_count: UNKNOWN_AGE,
            index_blob_count_known: false,
            index_blob_count: UNKNOWN_AGE,
            size_bytes_known: false,
            size_bytes: UNKNOWN_AGE,
            last_healthy_known: false,
            last_healthy_age_seconds: UNKNOWN_AGE,
            last_reverify_known: false,
            last_reverify_age_seconds: UNKNOWN_AGE,
            maintenance_has_run: false,
            maintenance_last_success_age_seconds: UNKNOWN_AGE,
        }
    }
}

/// Compile a preflight expression, enforcing the [`MAX_EXPR_LEN`] budget first
/// (shared with identity / `successExpr`). Maps a parse failure to
/// [`ExprError::PreflightExprCompile`](crate::error::ExprError::PreflightExprCompile).
fn compile(expr: &str) -> ValidationResult<Program> {
    if expr.len() > MAX_EXPR_LEN {
        return Err(ExprError::PreflightExprCompile {
            expr: expr.to_string(),
            reason: format!(
                "expression is {} bytes; the maximum is {MAX_EXPR_LEN}",
                expr.len()
            ),
        }
        .into());
    }
    Program::compile(expr).map_err(|e| {
        ExprError::PreflightExprCompile {
            expr: expr.to_string(),
            reason: e.to_string(),
        }
        .into()
    })
}

/// Build the CEL context: the `repository` and `maintenance` maps. Each is a JSON
/// object so int/bool/string values coexist under one variable (mirrors
/// `success_expr::context`'s `restored` object).
fn context<'a>(inputs: &PreflightInputs) -> Context<'a> {
    let mut ctx = Context::default();
    let repository = serde_json::json!({
        "phase": inputs.repository_phase,
        "ready": inputs.repository_ready,
        "backendReachable": inputs.backend_reachable,
        "snapshotCountKnown": inputs.snapshot_count_known,
        "snapshotCount": inputs.snapshot_count,
        "indexBlobCountKnown": inputs.index_blob_count_known,
        "indexBlobCount": inputs.index_blob_count,
        "sizeBytesKnown": inputs.size_bytes_known,
        "sizeBytes": inputs.size_bytes,
        "lastHealthyKnown": inputs.last_healthy_known,
        "lastHealthyAgeSeconds": inputs.last_healthy_age_seconds,
        "lastReverifyKnown": inputs.last_reverify_known,
        "lastReverifyAgeSeconds": inputs.last_reverify_age_seconds,
    });
    let maintenance = serde_json::json!({
        "hasRun": inputs.maintenance_has_run,
        "lastSuccessAgeSeconds": inputs.maintenance_last_success_age_seconds,
    });
    let _ = ctx.add_variable("repository", &repository);
    let _ = ctx.add_variable("maintenance", &maintenance);
    ctx
}

/// Evaluate a preflight expression against `inputs`, requiring a bool result. Maps
/// an evaluation failure to [`ExprError::PreflightExprEval`](crate::error::ExprError::PreflightExprEval) and a non-bool
/// result to [`ExprError::PreflightExprType`](crate::error::ExprError::PreflightExprType).
pub fn eval_preflight_expr(expr: &str, inputs: &PreflightInputs) -> ValidationResult<bool> {
    let program = compile(expr)?;
    let ctx = context(inputs);
    match program.execute(&ctx) {
        Ok(Value::Bool(b)) => Ok(b),
        Ok(other) => Err(ExprError::PreflightExprType {
            expr: expr.to_string(),
            got: other.type_of().to_string(),
        }
        .into()),
        Err(e) => Err(ExprError::PreflightExprEval {
            expr: expr.to_string(),
            reason: e.to_string(),
        }
        .into()),
    }
}

/// Validate a preflight expression at admission: it must compile, and — because
/// CEL reports an out-of-scope variable only at evaluation time — it must
/// trial-evaluate against a representative environment without referencing an
/// undeclared variable, returning a **bool**. Missing *map keys* on a
/// data-dependent index are tolerated, mirroring
/// [`crate::success_expr::validate_success_expr`].
pub fn validate_preflight_expr(expr: &str) -> ValidationResult {
    let program = compile(expr)?;
    // A representative non-trivial environment (observed values, not the sentinel)
    // so guards behave during the trial.
    let inputs = PreflightInputs {
        repository_phase: "Ready".to_string(),
        repository_ready: true,
        backend_reachable: true,
        snapshot_count_known: true,
        snapshot_count: 1,
        index_blob_count_known: true,
        index_blob_count: 1,
        size_bytes_known: true,
        size_bytes: 1,
        last_healthy_known: true,
        last_healthy_age_seconds: 1,
        last_reverify_known: true,
        last_reverify_age_seconds: 1,
        maintenance_has_run: true,
        maintenance_last_success_age_seconds: 1,
    };
    let ctx = context(&inputs);
    match program.execute(&ctx) {
        Ok(Value::Bool(_)) => Ok(()),
        Ok(other) => Err(ExprError::PreflightExprType {
            expr: expr.to_string(),
            got: other.type_of().to_string(),
        }
        .into()),
        // An undeclared-variable reference (typo / out-of-scope) is a hard reject;
        // other runtime errors (NoSuchKey on a data-dependent map index) tolerated.
        Err(cel::ExecutionError::UndeclaredReference(name)) => Err(ExprError::PreflightExprEval {
            expr: expr.to_string(),
            reason: format!("undeclared reference to '{name}'"),
        }
        .into()),
        Err(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests;
