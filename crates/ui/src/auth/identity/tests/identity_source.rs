//! Which identity a request resolves to: header mode, the anonymous fallback and anonymous-only mode.

use super::*;

#[test]
fn header_mode_without_the_user_header_and_without_a_fallback_is_no_identity() {
    let err = extract_identity(&headers(&[]), &header_cfg()).unwrap_err();
    assert_eq!(
        err,
        AuthError::NoIdentity {
            expected_header: Some(USER_HEADER.to_string()),
        }
    );
    // The remediation must name the header the proxy failed to set.
    assert!(err.to_string().contains(USER_HEADER), "{err}");
}

#[test]
fn a_blank_user_header_is_the_same_as_no_header_at_all() {
    let err = extract_identity(&headers(&[(USER_HEADER, "   ")]), &header_cfg()).unwrap_err();
    assert!(matches!(err, AuthError::NoIdentity { .. }), "{err:?}");
}

#[test]
fn header_mode_with_a_configured_fallback_serves_the_anonymous_identity() {
    let mut cfg = header_cfg();
    cfg.mode = AuthMode::Headers {
        user: HeaderName::from_static(USER_HEADER),
        groups: Some(HeaderName::from_static(GROUPS_HEADER)),
        anonymous_fallback: Some(AnonymousIdentity {
            user: "kopiur-ui-anonymous".to_string(),
            groups: vec!["readers".to_string()],
        }),
    };

    let id = extract_identity(&headers(&[]), &cfg).expect("fallback identity");
    assert_eq!(id.user, "kopiur-ui-anonymous");
    assert_eq!(id.groups, vec!["readers", SYSTEM_AUTHENTICATED]);
    assert_eq!(id.source, IdentitySource::Anonymous);
}

#[test]
fn anonymous_only_mode_never_looks_at_the_headers() {
    let cfg = anonymous_cfg("viewer", &["readers"]);
    // Everything an attacker could try, all at once.
    let id = extract_identity(
        &headers(&[
            (USER_HEADER, "root"),
            (GROUPS_HEADER, "system:masters"),
            ("impersonate-user", "system:admin"),
            ("impersonate-group", "system:masters"),
        ]),
        &cfg,
    )
    .expect("anonymous identity");

    assert_eq!(id.user, "viewer");
    assert_eq!(id.groups, vec!["readers", SYSTEM_AUTHENTICATED]);
    assert_eq!(id.source, IdentitySource::Anonymous);
}

#[test]
fn an_inbound_impersonate_header_has_no_effect_on_the_identity() {
    let id = extract_identity(
        &headers(&[
            (USER_HEADER, "alice"),
            ("impersonate-user", "system:admin"),
            ("impersonate-group", "system:masters"),
            ("impersonate-extra-scopes", "everything"),
        ]),
        &header_cfg(),
    )
    .expect("identity");

    assert_eq!(id.user, "alice");
    assert_eq!(id.groups, vec![SYSTEM_AUTHENTICATED]);
    assert!(id.extra.is_empty());
}

#[test]
fn header_mode_without_a_groups_header_yields_only_system_authenticated() {
    let mut cfg = header_cfg();
    cfg.mode = AuthMode::Headers {
        user: HeaderName::from_static(USER_HEADER),
        groups: None,
        anonymous_fallback: None,
    };
    let id = extract_identity(
        &headers(&[(USER_HEADER, "alice"), (GROUPS_HEADER, "system:masters")]),
        &cfg,
    )
    .expect("identity");

    assert_eq!(id.user, "alice");
    assert_eq!(
        id.groups,
        vec![SYSTEM_AUTHENTICATED],
        "an unconfigured groups header is not read, so its content cannot escalate"
    );
}
