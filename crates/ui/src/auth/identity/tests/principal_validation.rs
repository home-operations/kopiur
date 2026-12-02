//! Principal and group validation: system names, byte/charset limits, group-count bounds, the allowlist and the email header.

use super::*;

#[test]
fn a_system_group_from_the_proxy_is_refused() {
    for group in ["system:masters", "system:serviceaccounts", "system:nodes"] {
        let err = extract_identity(
            &headers(&[(USER_HEADER, "alice"), (GROUPS_HEADER, group)]),
            &header_cfg(),
        )
        .unwrap_err();
        assert!(
            matches!(err, AuthError::ForbiddenPrincipal { ref principal, .. }
                         if principal == group),
            "{group} must never be impersonated, got {err:?}"
        );
    }
}

#[test]
fn a_system_user_from_the_proxy_is_refused() {
    let err = extract_identity(
        &headers(&[(USER_HEADER, "system:kube-controller-manager")]),
        &header_cfg(),
    )
    .unwrap_err();
    assert!(
        matches!(err, AuthError::ForbiddenPrincipal { ref principal, .. }
                     if principal == "system:kube-controller-manager"),
        "{err:?}"
    );
}

#[test]
fn an_allowlisted_system_group_is_still_refused() {
    // The allowlist narrows what may be impersonated; it can never widen it.
    let mut cfg = header_cfg();
    cfg.allowed_groups = Some(BTreeSet::from(["system:masters".to_string()]));

    let err = extract_identity(
        &headers(&[(USER_HEADER, "alice"), (GROUPS_HEADER, "system:masters")]),
        &cfg,
    )
    .unwrap_err();
    assert!(
        matches!(err, AuthError::ForbiddenPrincipal { .. }),
        "{err:?}"
    );
}

#[test]
fn the_allowlist_intersects_and_still_leaves_system_authenticated() {
    let mut cfg = header_cfg();
    cfg.allowed_groups = Some(BTreeSet::from(["ops".to_string()]));

    let kept = extract_identity(
        &headers(&[(USER_HEADER, "alice"), (GROUPS_HEADER, "ops,dev")]),
        &cfg,
    )
    .expect("identity");
    assert_eq!(kept.groups, vec!["ops", SYSTEM_AUTHENTICATED]);

    let none = extract_identity(
        &headers(&[(USER_HEADER, "alice"), (GROUPS_HEADER, "dev,marketing")]),
        &cfg,
    )
    .expect("identity");
    assert_eq!(
        none.groups,
        vec![SYSTEM_AUTHENTICATED],
        "a caller with no allowed group is still authenticated"
    );
}

#[test]
fn a_principal_over_the_byte_limit_is_refused() {
    let long = "a".repeat(MAX_PRINCIPAL_BYTES + 1);
    let err = extract_identity(&headers(&[(USER_HEADER, &long)]), &header_cfg()).unwrap_err();
    assert!(
        matches!(err, AuthError::InvalidHeaderValue { ref header, .. } if header == USER_HEADER),
        "{err:?}"
    );
    assert!(err.to_string().contains("512-byte limit"), "{err}");
}

#[test]
fn a_principal_that_is_not_visible_ascii_is_refused() {
    // A tab is a legal `HeaderValue` byte, so only this check catches it.
    let err =
        extract_identity(&headers(&[(USER_HEADER, "alice\tbob")]), &header_cfg()).unwrap_err();
    assert!(
        matches!(err, AuthError::InvalidHeaderValue { .. }),
        "{err:?}"
    );
}

#[test]
fn an_interior_space_is_a_legal_principal() {
    // Active Directory / LDAP / Authelia groups like "Domain Users" are
    // ordinary, and Kubernetes accepts them; refusing the space 400'd every
    // request from such a directory.
    let id = extract_identity(
        &headers(&[
            (USER_HEADER, "Jane Doe"),
            (GROUPS_HEADER, "Domain Users, Admins"),
        ]),
        &header_cfg(),
    )
    .expect("identity");
    assert_eq!(id.user, "Jane Doe");
    assert_eq!(
        id.groups,
        vec!["Admins", "Domain Users", SYSTEM_AUTHENTICATED]
    );
}

#[test]
fn more_groups_than_the_bound_is_refused() {
    let many: Vec<String> = (0..=MAX_GROUPS).map(|i| format!("g{i}")).collect();
    let err = extract_identity(
        &headers(&[(USER_HEADER, "alice"), (GROUPS_HEADER, &many.join(","))]),
        &header_cfg(),
    )
    .unwrap_err();

    // `system:authenticated` is appended, so 65 asserted groups become 66.
    assert_eq!(
        err,
        AuthError::TooManyGroups {
            count: MAX_GROUPS + 2,
            max: MAX_GROUPS,
        }
    );
}

#[test]
fn a_flood_of_repeated_groups_is_stopped_while_it_is_being_read() {
    // Deduping would collapse these to one group, so only the raw guard in
    // the parse loop stops the work — the point is to refuse before
    // validating and allocating 10 000 strings, not after.
    let flood = vec!["ops"; 10_000].join(",");
    let err = extract_identity(
        &headers(&[(USER_HEADER, "alice"), (GROUPS_HEADER, &flood)]),
        &header_cfg(),
    )
    .unwrap_err();

    assert!(
        matches!(err, AuthError::TooManyGroups { count, max } if count > max),
        "{err:?}"
    );
}

#[test]
fn exactly_the_bound_is_accepted() {
    let many: Vec<String> = (0..MAX_GROUPS - 1).map(|i| format!("g{i}")).collect();
    let id = extract_identity(
        &headers(&[(USER_HEADER, "alice"), (GROUPS_HEADER, &many.join(","))]),
        &header_cfg(),
    )
    .expect("identity");
    assert_eq!(id.groups.len(), MAX_GROUPS);
}

#[test]
fn email_is_display_only_unless_it_is_a_configured_extra_key() {
    let sent = &[(USER_HEADER, "alice"), (EMAIL_HEADER, "alice@example.com")];

    let display_only = extract_identity(&headers(sent), &header_cfg()).expect("identity");
    assert_eq!(display_only.email.as_deref(), Some("alice@example.com"));
    assert!(
        display_only.extra.is_empty(),
        "an extra the ClusterRole does not name must never be emitted"
    );

    let mut cfg = header_cfg();
    cfg.extra_keys = vec![EMAIL_EXTRA_KEY.to_string()];
    let impersonated = extract_identity(&headers(sent), &cfg).expect("identity");
    assert_eq!(
        impersonated.extra.get(EMAIL_EXTRA_KEY),
        Some(&vec!["alice@example.com".to_string()])
    );
}

#[test]
fn the_email_header_is_validated_like_any_other_principal() {
    let err = extract_identity(
        &headers(&[(USER_HEADER, "alice"), (EMAIL_HEADER, "a\tb@example.com")]),
        &header_cfg(),
    )
    .unwrap_err();
    assert!(
        matches!(err, AuthError::InvalidHeaderValue { ref header, .. } if header == EMAIL_HEADER),
        "{err:?}"
    );
}

#[test]
fn only_system_authenticated_escapes_the_deny_list() {
    assert!(!is_forbidden_principal(SYSTEM_AUTHENTICATED));
    assert!(!is_forbidden_principal("alice"));
    assert!(!is_forbidden_principal("systemd"));
    assert!(is_forbidden_principal("system:masters"));
    assert!(is_forbidden_principal("system:anonymous"));
    assert!(is_forbidden_principal("system:"));
}
