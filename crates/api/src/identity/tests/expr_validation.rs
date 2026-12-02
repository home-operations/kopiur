use super::*;
use crate::error::IdentityError;

// --- validate_identity_expr (admission-time check, ADR-0004 §5) ---

#[test]
fn validate_accepts_valid_string_exprs() {
    assert!(validate_identity_expr("namespace").is_ok());
    assert!(validate_identity_expr("namespace + '-' + policyName").is_ok());
    assert!(validate_identity_expr("'team' in labels ? labels['team'] : namespace").is_ok());
    // Data-dependent map index is tolerated (the real object may supply the key).
    assert!(validate_identity_expr("namespace + (labels['env'] == 'prod' ? '-prod' : '')").is_ok());
}

#[test]
fn validate_rejects_syntax_error() {
    let err = validate_identity_expr("namespace +").unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Identity(IdentityError::IdentityExprCompile { .. })
    ));
}

#[test]
fn validate_rejects_out_of_scope_variable() {
    // `namspace` is a typo — an undeclared reference, caught at trial-eval.
    let err = validate_identity_expr("namspace").unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Identity(IdentityError::IdentityExprEval { .. })
    ));
}

#[test]
fn validate_rejects_non_string_result() {
    // A bool/int result is not a valid hostname/username.
    let err = validate_identity_expr("1 + 1").unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Identity(IdentityError::IdentityExprType { .. })
    ));
}

#[test]
fn validate_rejects_over_length_expr() {
    let long = format!("'{}'", "a".repeat(MAX_EXPR_LEN));
    let err = validate_identity_expr(&long).unwrap_err();
    assert!(matches!(
        err,
        ValidationError::Identity(IdentityError::IdentityExprCompile { .. })
    ));
}

/// `namespace` is a CEL reserved word (enforced from `cel` 0.14.5); only its
/// bare variable references may be aliased — never text the user quoted, a
/// comment, or a field selector, all of which CEL already accepts as written.
#[test]
fn alias_rewrites_only_the_namespace_variable() {
    let cases = [
        ("namespace", "__nsvar__"),
        (
            "namespace + '-' + policyName",
            "__nsvar__ + '-' + policyName",
        ),
        ("namespace+namespace", "__nsvar__+__nsvar__"),
        // Not a variable: string/bytes literals in every quoting form.
        ("'namespace'", "'namespace'"),
        (r#""namespace""#, r#""namespace""#),
        ("'''a namespace'''", "'''a namespace'''"),
        (r#""""namespace""""#, r#""""namespace""""#),
        (r"r'namespace\'", r"r'namespace\'"),
        ("b'namespace'", "b'namespace'"),
        ("rb'namespace'", "rb'namespace'"),
        // An escaped quote does not end a literal early.
        (
            r"'it\'s namespace' + namespace",
            r"'it\'s namespace' + __nsvar__",
        ),
        // Field selectors may be reserved words, and stay so.
        ("labels.namespace", "labels.namespace"),
        ("labels . namespace", "labels . namespace"),
        // A comment.
        (
            "namespace // the namespace\n",
            "__nsvar__ // the namespace\n",
        ),
        // Longer identifiers that merely contain it.
        ("namespaces + my_namespace", "namespaces + my_namespace"),
        // Number suffixes are not identifiers.
        ("1e3 + 0xFF", "1e3 + 0xFF"),
        ("'ü' + namespace", "'ü' + __nsvar__"),
    ];
    for (input, want) in cases {
        assert_eq!(alias_namespace_ident(input), want, "input: {input:?}");
    }
}

#[test]
fn namespace_variable_resolves_and_quoted_namespace_stays_text() {
    let labels = BTreeMap::from([("namespace".to_string(), "from-label".to_string())]);
    let d = defaults(
        Some("'namespace=' + namespace"),
        Some("labels.namespace + '/' + labels['namespace']"),
    );
    let mut i = inputs("p", "billing", None, Some(&d), None);
    i.labels = Some(&labels);
    let r = resolve_identity(&i).unwrap();
    assert_eq!(r.hostname, "namespace=billing");
    assert_eq!(r.username, "from-label/from-label");
}

#[test]
fn compile_errors_quote_the_expression_the_user_wrote() {
    let err = validate_identity_expr("namespace +")
        .unwrap_err()
        .to_string();
    assert!(!err.contains(NAMESPACE_ALIAS), "alias leaked: {err}");
    assert!(err.contains("namespace +"), "{err}");
}

/// The error must be exactly what `cel` reports for an expression of the
/// same shape with no reserved word in it — position and caret included.
#[test]
fn compile_error_positions_match_the_users_text() {
    let ours = validate_identity_expr("policyName + namespace + )")
        .unwrap_err()
        .to_string();
    let same_shape = Program::compile("policyName + xxxxxxxxx + )")
        .unwrap_err()
        .to_string()
        .replace("xxxxxxxxx", "namespace");
    assert!(
        ours.contains(&same_shape),
        "ours: {ours}\nwant: {same_shape}"
    );
}

/// A literal the user wrote is never rewritten in an error, even when it
/// spells the alias.
#[test]
fn compile_errors_keep_a_literal_that_spells_the_alias() {
    let err = validate_identity_expr("'__nsvar__' + namespace +")
        .unwrap_err()
        .to_string();
    assert!(err.contains("'__nsvar__' + namespace +"), "{err}");
}

/// Each quoted line is restored by its own line number, so restoring one
/// can never rewrite text in another — here, line 1's literal that spells
/// the alias, while line 2 is nothing but the alias.
#[test]
fn multiline_errors_restore_each_line_independently() {
    let err = validate_identity_expr("'__nsvar__' + namespace +\nnamespace + )")
        .unwrap_err()
        .to_string();
    assert!(err.contains("<input>:2:13"), "{err}");
    assert!(err.contains("| namespace + )\n"), "{err}");

    // The case a plain search gets wrong: line 2 is the alias and nothing
    // else, which a search would also find inside line 1's literal.
    let expr = "'__nsvar__' + namespace +\nnamespace";
    let restored = restore_source(
        "ERROR: <input>:1:1: x\n| '__nsvar__' + __nsvar__ +\n| ^\n\
             ERROR: <input>:2:1: y\n| __nsvar__\n| ^",
        expr,
        &alias_namespace_ident(expr),
    );
    assert_eq!(
        restored,
        "ERROR: <input>:1:1: x\n| '__nsvar__' + namespace +\n| ^\n\
             ERROR: <input>:2:1: y\n| namespace\n| ^"
    );
}

/// A message that is not cel's quoted-source shape passes through as is.
#[test]
fn restore_source_leaves_other_messages_alone() {
    let msg = "No such key: __nsvar__";
    assert_eq!(restore_source(msg, "namespace", "__nsvar__"), msg);
}

#[test]
fn other_reserved_words_are_still_rejected() {
    assert!(validate_identity_expr("package").is_err());
}
