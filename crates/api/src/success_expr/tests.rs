use super::*;
use crate::error::{ExprError, ValidationError};

fn inputs(files: i64, errors: i64) -> SuccessExprInputs<'static> {
    SuccessExprInputs {
        stats: VerifyStats {
            files,
            bytes: files * 100,
            errors,
        },
        snapshot: BTreeMap::from([("id".to_string(), "k1".to_string())]),
        restored: None,
        tier: "quick".to_string(),
        _marker: std::marker::PhantomData,
    }
}

#[test]
fn evaluates_true_and_false() {
    let expr = "stats.files > 0 && stats.errors == 0";
    assert!(eval_success_expr(expr, &inputs(5, 0)).unwrap());
    // Zero files → the silent-empty-success guard fails.
    assert!(!eval_success_expr(expr, &inputs(0, 0)).unwrap());
    // Errors present → fails.
    assert!(!eval_success_expr(expr, &inputs(5, 2)).unwrap());
}

#[test]
fn deep_restored_environment_is_available() {
    let mut i = inputs(3, 0);
    i.restored = Some(RestoredStats {
        files: 3,
        checksum_matches: true,
    });
    assert!(eval_success_expr("restored.files > 0 && restored.checksumMatches", &i).unwrap());
    i.restored = Some(RestoredStats {
        files: 3,
        checksum_matches: false,
    });
    assert!(!eval_success_expr("restored.checksumMatches", &i).unwrap());
}

#[test]
fn snapshot_metadata_is_available() {
    let i = inputs(1, 0);
    assert!(eval_success_expr("snapshot.id == 'k1'", &i).unwrap());
}

#[test]
fn tier_is_available_for_branching() {
    // `inputs` is the quick tier; a tier-aware predicate must see it.
    let i = inputs(5, 0);
    assert_eq!(i.tier, "quick");
    let expr = "tier == 'deep' ? restored.checksumMatches : stats.files > 0";
    assert!(eval_success_expr(expr, &i).unwrap());
    // The deep branch reads `restored` (empty for quick) only when tier=='deep'.
    let mut d = inputs(5, 0);
    d.tier = "deep".to_string();
    d.restored = Some(RestoredStats {
        files: 5,
        checksum_matches: true,
    });
    assert!(eval_success_expr(expr, &d).unwrap());
    d.restored = Some(RestoredStats {
        files: 5,
        checksum_matches: false,
    });
    assert!(!eval_success_expr(expr, &d).unwrap());
}

#[test]
fn non_bool_result_is_an_error() {
    let err = eval_success_expr("stats.files", &inputs(1, 0)).unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Expr(ExprError::SuccessExprType { .. })
    ));
}

#[test]
fn typo_is_an_error() {
    let err = eval_success_expr("statss.files > 0", &inputs(1, 0)).unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Expr(ExprError::SuccessExprEval { .. })
    ));
}

// --- validate_success_expr (admission) ---

#[test]
fn validate_accepts_valid_bool_exprs() {
    assert!(validate_success_expr("stats.files > 0 && stats.errors == 0").is_ok());
    assert!(validate_success_expr("restored.checksumMatches").is_ok());
    assert!(validate_success_expr("snapshot.id != ''").is_ok());
    // A tier-aware predicate validates against the trial environment.
    assert!(
        validate_success_expr("tier == 'deep' ? restored.checksumMatches : stats.files > 0")
            .is_ok()
    );
    // Data-dependent map index on snapshot is tolerated.
    assert!(validate_success_expr("snapshot.id != '' && stats.errors == 0").is_ok());
}

#[test]
fn validate_rejects_syntax_error() {
    let err = validate_success_expr("stats.files >").unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Expr(ExprError::SuccessExprCompile { .. })
    ));
}

#[test]
fn validate_rejects_out_of_scope_variable() {
    let err = validate_success_expr("bogus > 0").unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Expr(ExprError::SuccessExprEval { .. })
    ));
}

#[test]
fn validate_rejects_non_bool_result() {
    let err = validate_success_expr("stats.files + 1").unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Expr(ExprError::SuccessExprType { .. })
    ));
}

#[test]
fn validate_rejects_over_length_expr() {
    let long = format!("stats.files == {} ", "1".repeat(MAX_EXPR_LEN));
    let err = validate_success_expr(&long).unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Expr(ExprError::SuccessExprCompile { .. })
    ));
}
