use super::*;
use crate::error::{ExprError, ValidationError};

fn ready_inputs() -> PreflightInputs {
    PreflightInputs {
        repository_phase: "Ready".to_string(),
        repository_ready: true,
        backend_reachable: true,
        snapshot_count_known: true,
        snapshot_count: 12,
        index_blob_count_known: true,
        index_blob_count: 5,
        size_bytes_known: true,
        size_bytes: 4096,
        last_healthy_known: true,
        last_healthy_age_seconds: 60,
        last_reverify_known: true,
        last_reverify_age_seconds: 120,
        maintenance_has_run: true,
        maintenance_last_success_age_seconds: 3600,
    }
}

#[test]
fn evaluates_true_and_false() {
    let i = ready_inputs();
    assert!(eval_preflight_expr("repository.ready", &i).unwrap());
    assert!(eval_preflight_expr("repository.snapshotCount >= 0", &i).unwrap());
    assert!(!eval_preflight_expr("repository.snapshotCount > 1000000", &i).unwrap());
}

#[test]
fn maintenance_freshness_with_guard() {
    let i = ready_inputs(); // last success 1h ago
    let expr = "maintenance.hasRun && maintenance.lastSuccessAgeSeconds < 604800";
    assert!(eval_preflight_expr(expr, &i).unwrap());
}

#[test]
fn unknown_age_fails_closed_for_freshness() {
    // The headline fail-closed property: a naive `< 7d` freshness check must
    // BLOCK (eval false) when the value was never observed, not silently pass.
    let mut i = ready_inputs();
    i.maintenance_has_run = false;
    i.maintenance_last_success_age_seconds = UNKNOWN_AGE;
    assert!(
        !eval_preflight_expr("maintenance.lastSuccessAgeSeconds < 604800", &i).unwrap(),
        "i64::MAX sentinel must make a naive freshness check fail closed"
    );
    // The explicit guard reads the same way.
    assert!(
        !eval_preflight_expr(
            "maintenance.hasRun && maintenance.lastSuccessAgeSeconds < 604800",
            &i
        )
        .unwrap()
    );
}

#[test]
fn unobserved_count_must_be_guarded_with_known() {
    // A count sentinel of i64::MAX fails OPEN for a `> 0` check, so a naive
    // "repo is populated" guard wrongly passes before the first catalog scan.
    let mut i = ready_inputs();
    i.snapshot_count_known = false;
    i.snapshot_count = UNKNOWN_AGE;
    assert!(
        eval_preflight_expr("repository.snapshotCount > 0", &i).unwrap(),
        "the count sentinel is i64::MAX, so an UNGUARDED > 0 check fails open"
    );
    // The `*Known` companion lets the user guard it explicitly (fail closed).
    assert!(
        !eval_preflight_expr(
            "repository.snapshotCountKnown && repository.snapshotCount > 0",
            &i
        )
        .unwrap(),
        "guarding with snapshotCountKnown blocks when the count is unobserved"
    );
}

#[test]
fn known_bools_are_available() {
    let mut i = ready_inputs();
    i.last_healthy_known = false;
    i.last_healthy_age_seconds = UNKNOWN_AGE;
    assert!(!eval_preflight_expr("repository.lastHealthyKnown", &i).unwrap());
    assert!(eval_preflight_expr("repository.backendReachable", &i).unwrap());
}

#[test]
fn non_bool_result_is_an_error() {
    let err = eval_preflight_expr("repository.snapshotCount", &ready_inputs()).unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Expr(ExprError::PreflightExprType { .. })
    ));
}

#[test]
fn typo_is_an_error() {
    // An undeclared top-level variable (typo) fails at evaluation.
    let err = eval_preflight_expr("repositoryy.ready", &ready_inputs()).unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Expr(ExprError::PreflightExprEval { .. })
    ));
}

// --- validate_preflight_expr (admission) ---

#[test]
fn validate_accepts_valid_bool_exprs() {
    assert!(validate_preflight_expr("repository.ready").is_ok());
    assert!(
        validate_preflight_expr("maintenance.hasRun && maintenance.lastSuccessAgeSeconds < 604800")
            .is_ok()
    );
    assert!(validate_preflight_expr("repository.sizeBytes >= 0").is_ok());
    assert!(
        validate_preflight_expr("repository.backendReachable && repository.snapshotCount >= 0")
            .is_ok()
    );
}

#[test]
fn validate_rejects_syntax_error() {
    let err = validate_preflight_expr("repository.ready &&").unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Expr(ExprError::PreflightExprCompile { .. })
    ));
}

#[test]
fn validate_rejects_out_of_scope_variable() {
    let err = validate_preflight_expr("bogus > 0").unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Expr(ExprError::PreflightExprEval { .. })
    ));
}

#[test]
fn validate_rejects_non_bool_result() {
    // A string-valued expression is not a pass/fail predicate.
    let err = validate_preflight_expr("repository.phase").unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Expr(ExprError::PreflightExprType { .. })
    ));
}

#[test]
fn validate_rejects_over_length_expr() {
    let long = format!("repository.snapshotCount == {} ", "1".repeat(MAX_EXPR_LEN));
    let err = validate_preflight_expr(&long).unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Expr(ExprError::PreflightExprCompile { .. })
    ));
}
