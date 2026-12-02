//! Rows for the CEL/identity domains (`IdentityError`, `ExprError`).

use crate::error::{ExprError, IdentityError};

use super::Row;

/// See [`super::Row`].
pub(super) fn rows() -> Vec<Row> {
    vec![
        (
            "IdentityExprCompile",
            "Identity",
            IdentityError::IdentityExprCompile {
                expr: "ns +".to_string(),
                reason: "syntax error".to_string(),
            }
            .into(),
            "identity CEL expression \"ns +\" failed to compile: syntax error (check the CEL syntax)",
        ),
        (
            "IdentityExprEval",
            "Identity",
            IdentityError::IdentityExprEval {
                expr: "nmspace".to_string(),
                reason: "undeclared reference".to_string(),
            }
            .into(),
            "identity CEL expression \"nmspace\" failed to evaluate: undeclared reference (available variables: namespace, policyName, labels, annotations, cluster)",
        ),
        (
            "IdentityExprType",
            "Identity",
            IdentityError::IdentityExprType {
                expr: "1".to_string(),
                got: "int".to_string(),
            }
            .into(),
            "identity CEL expression \"1\" must return a string, got int",
        ),
        (
            "IdentityCollision",
            "Identity",
            IdentityError::IdentityCollision {
                identity: "u@h".to_string(),
                conflict: "ns/other".to_string(),
                repo: "Repository/ns/r".to_string(),
            }
            .into(),
            "resolved identity \"u@h\" is already used by SnapshotPolicy \"ns/other\" in repository Repository/ns/r; two policies cannot share a kopia identity. Fix: set a distinct spec.identity, or use a different repository",
        ),
        (
            "IdentityComponentInvalid",
            "Identity",
            IdentityError::IdentityComponentInvalid {
                field: "spec.identity.username".to_string(),
                value: "a@b".to_string(),
                reason: "must not contain @".to_string(),
            }
            .into(),
            "spec.identity.username \"a@b\" is not a valid kopia identity component: must not contain @",
        ),
        (
            "IdentitySourcePathInvalid",
            "Identity",
            IdentityError::IdentitySourcePathInvalid {
                field: "spec.sources[0].sourcePathOverride".to_string(),
                value: "".to_string(),
                reason: "must be non-empty".to_string(),
            }
            .into(),
            "spec.sources[0].sourcePathOverride \"\" is not a valid kopia source path: must be non-empty",
        ),
        (
            "ClusterNameInvalid",
            "Identity",
            IdentityError::ClusterNameInvalid {
                value: "a.b".to_string(),
                reason: "must not contain a dot".to_string(),
            }
            .into(),
            "identityDefaults.cluster \"a.b\" is not a valid cluster identity suffix: must not contain a dot",
        ),
        (
            "IdentityWouldFork",
            "Identity",
            IdentityError::IdentityWouldFork {
                old: "u@h1".to_string(),
                new: "u@h2".to_string(),
            }
            .into(),
            "this edit changes the policy's kopia identity (\"u@h1\" → \"u@h2\") but it already has snapshots — new snapshots start a separate history that shares retention with the old one, and restore/verify only see the new identity. Fix: add annotation kopiur.home-operations.com/allow-identity-change (any non-empty value)",
        ),
        (
            "IdentityWouldForkInRepository",
            "Identity",
            IdentityError::IdentityWouldForkInRepository {
                repo: "Repository/ns/r".to_string(),
                old: "u@h1".to_string(),
                new: "u@h2".to_string(),
            }
            .into(),
            "this edit changes the policy's kopia identity in repository Repository/ns/r (\"u@h1\" → \"u@h2\") but it already has snapshots — new snapshots start a separate history that shares retention with the old one, and restore/verify only see the new identity. Fix: add annotation kopiur.home-operations.com/allow-identity-change (any non-empty value)",
        ),
        (
            "IdentityForkUncheckable",
            "Identity",
            IdentityError::IdentityForkUncheckable {
                repo: "Repository/ns/r".to_string(),
                old: "u@h1".to_string(),
            }
            .into(),
            "this edit changes the labels, annotations or spec.identity of a policy that already has snapshots (identity \"u@h1\"), but repository Repository/ns/r does not exist yet, so whether its identityDefaults would give the policy a new kopia identity — starting a separate history — cannot be checked. Fix: create repository Repository/ns/r first and re-apply this edit, or add annotation kopiur.home-operations.com/allow-identity-change (any non-empty value) if a new identity is intended",
        ),
        (
            "RepositoryIdentityWouldFork",
            "Identity",
            IdentityError::RepositoryIdentityWouldFork {
                consumers: (1..=7).map(|i| format!("ns/p{i}")).collect(),
            }
            .into(),
            "this identityDefaults edit would change the kopia identity of 7 SnapshotPolicy consumer(s) with existing snapshot history (ns/p1, ns/p2, ns/p3, ns/p4, ns/p5, and 2 more) — their new snapshots start a separate history, and restore/verify only see the new identity. Fix: add annotation kopiur.home-operations.com/allow-identity-change (any non-empty value), or first set an explicit spec.identity (username and hostname) on those policies",
        ),
        (
            "SuccessExprCompile",
            "Expr",
            ExprError::SuccessExprCompile {
                expr: "stats +".to_string(),
                reason: "syntax error".to_string(),
            }
            .into(),
            "successExpr \"stats +\" failed to compile: syntax error (check the CEL syntax)",
        ),
        (
            "SuccessExprEval",
            "Expr",
            ExprError::SuccessExprEval {
                expr: "stat.files".to_string(),
                reason: "undeclared reference".to_string(),
            }
            .into(),
            "successExpr \"stat.files\" failed to evaluate: undeclared reference (available variables: stats, snapshot, restored)",
        ),
        (
            "SuccessExprType",
            "Expr",
            ExprError::SuccessExprType {
                expr: "1".to_string(),
                got: "int".to_string(),
            }
            .into(),
            "successExpr \"1\" must return a bool, got int",
        ),
        (
            "PreflightExprCompile",
            "Expr",
            ExprError::PreflightExprCompile {
                expr: "repository +".to_string(),
                reason: "syntax error".to_string(),
            }
            .into(),
            "preflight check expression \"repository +\" failed to compile: syntax error (check the CEL syntax)",
        ),
        (
            "PreflightExprEval",
            "Expr",
            ExprError::PreflightExprEval {
                expr: "repo.ready".to_string(),
                reason: "undeclared reference".to_string(),
            }
            .into(),
            "preflight check expression \"repo.ready\" failed to evaluate: undeclared reference (available variables: repository.{phase,ready,backendReachable,snapshotCountKnown,snapshotCount,indexBlobCountKnown,indexBlobCount,sizeBytesKnown,sizeBytes,lastHealthyKnown,lastHealthyAgeSeconds,lastReverifyKnown,lastReverifyAgeSeconds}, maintenance.{hasRun,lastSuccessAgeSeconds})",
        ),
        (
            "PreflightExprType",
            "Expr",
            ExprError::PreflightExprType {
                expr: "1".to_string(),
                got: "int".to_string(),
            }
            .into(),
            "preflight check expression \"1\" must return a bool, got int",
        ),
    ]
}
