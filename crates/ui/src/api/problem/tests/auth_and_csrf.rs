//! Auth and CSRF refusals as problems.

use super::*;

// --- auth and CSRF ------------------------------------------------------

#[test]
fn no_identity_is_a_401_naming_the_expected_header() {
    let api = ApiError::from(AuthError::NoIdentity {
        expected_header: Some("x-forwarded-user".to_string()),
    });
    assert_eq!(api.0.status, 401);
    assert_eq!(api.0.r#type, "urn:kopiur:problem:no-identity");
    assert!(api.0.fix.contains("x-forwarded-user"), "{}", api.0.fix);
}

#[test]
fn both_proxy_secret_failures_are_byte_identical_on_the_wire() {
    // Any difference between "no token" and "wrong token" is a probe for
    // whether a shared secret is configured at all.
    let missing = ApiError::from(AuthError::ProxySecretMissing).0;
    let mismatch = ApiError::from(AuthError::ProxySecretMismatch).0;

    assert_eq!(missing.status, 401);
    assert_eq!(missing.r#type, "urn:kopiur:problem:proxy-secret");
    assert_eq!(
        serde_json::to_string(&missing).expect("serializable"),
        serde_json::to_string(&mismatch).expect("serializable"),
        "every field, including detail, must be identical"
    );
}

#[test]
fn the_unwired_placeholder_is_a_500_not_an_identity() {
    let api = ApiError::from(AuthError::NotWired);
    assert_eq!(api.0.status, 500);
    assert_eq!(api.0.r#type, "urn:kopiur:problem:not-wired");
    assert!(api.0.what.contains("without wiring"), "{}", api.0.what);
    assert!(api.0.fix.contains("report it"), "{}", api.0.fix);
}

#[test]
fn a_client_that_cannot_be_built_is_a_500_never_a_request_run_as_the_ui() {
    let api = ApiError::from(ClientBuildError::from(InvalidIdentityHeader {
        what: IdentityHeaderKind::User,
        value: "alice\nbob".to_string(),
    }));

    assert_eq!(api.0.status, 500);
    assert_eq!(api.0.r#type, "urn:kopiur:problem:client-build");
    assert!(api.0.why.contains("user"), "{}", api.0.why);
    assert!(
        api.0.why.contains("ServiceAccount"),
        "the why must say what the alternative would have been: {}",
        api.0.why
    );
}

#[test]
fn the_remaining_auth_failures_map_to_their_statuses() {
    let cases = [
        (
            AuthError::InvalidHeaderValue {
                header: "x-forwarded-user".to_string(),
                reason: "the value is empty".to_string(),
            },
            400,
            "urn:kopiur:problem:invalid-header-value",
        ),
        (
            AuthError::ForbiddenPrincipal {
                principal: "system:masters".to_string(),
                why: "the system: namespace is reserved",
            },
            403,
            "urn:kopiur:problem:forbidden-principal",
        ),
        (
            AuthError::MalformedGroupsHeader {
                header: "x-user-groups".to_string(),
                format: crate::config::GroupsFormat::Base64Json,
                reason: "the value is not base64".to_string(),
            },
            400,
            "urn:kopiur:problem:invalid-header-value",
        ),
        (
            AuthError::TooManyGroups { count: 99, max: 64 },
            400,
            "urn:kopiur:problem:too-many-groups",
        ),
    ];
    for (error, status, r#type) in cases {
        let api = ApiError::from(error);
        assert_eq!(api.0.status, status, "{type}");
        assert_eq!(api.0.r#type, r#type);
        assert!(!api.0.fix.is_empty(), "{type}");
    }
}

#[test]
fn every_csrf_refusal_is_one_403_class_with_its_own_remediation() {
    let cases = [
        CsrfError::MissingRequestHeader,
        CsrfError::WrongContentType {
            got: "text/plain".to_string(),
        },
        CsrfError::CrossSite {
            sec_fetch_site: "cross-site".to_string(),
        },
        CsrfError::OriginMismatch {
            origin: "https://evil.example".to_string(),
            host: "kopiur.example".to_string(),
        },
    ];
    let mut fixes = Vec::new();
    for error in cases {
        let api = ApiError::from(error);
        assert_eq!(api.0.status, 403);
        assert_eq!(api.0.r#type, "urn:kopiur:problem:csrf");
        assert!(
            !api.0.why.contains("Fix:"),
            "the remediation belongs in fix, not repeated inside why: {}",
            api.0.why
        );
        assert!(!api.0.why.is_empty());
        fixes.push(api.0.fix);
    }
    assert!(fixes.iter().any(|f| f.contains("X-Kopiur-Request")));
    assert!(fixes.iter().any(|f| f.contains("application/json")));
}
