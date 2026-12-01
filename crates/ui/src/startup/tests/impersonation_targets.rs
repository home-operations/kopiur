//! Which impersonations the startup review checks, and that the generated role grants each.

use super::*;

// --- impersonation targets ---------------------------------------------

/// Render targets the way the error message and the review do, so a test
/// failure reads like the thing an operator would paste into `can-i`.
fn shown(cfg: &UiConfig) -> Vec<String> {
    impersonation_targets(cfg)
        .iter()
        .map(ToString::to_string)
        .collect()
}

#[test]
fn the_two_mandatory_impersonation_resources_are_always_checked() {
    assert_eq!(
        shown(&config(&[])),
        ["users/viewer", "groups/system:authenticated"],
    );
}

/// The regression this whole type exists for.
///
/// Anonymous mode's ClusterRole pins `resourceNames`, and a name-scoped RBAC
/// rule does not answer the unnamed question. The startup check asked the
/// unnamed question anyway, so the apiserver said no, `/readyz` stayed 503
/// for the pod's whole life, and Helm rolled the release back after four
/// attempts — with both halves individually correct. Found by deploying it,
/// not by reading it: the previous version of the test above asserted bare
/// `["users", "groups"]` against an anonymous-mode config and so agreed with
/// the bug.
#[test]
fn anonymous_mode_asks_about_the_one_identity_its_rbac_actually_grants() {
    let mut cfg = config(&[]);
    cfg.auth.mode = AuthMode::AnonymousOnly(AnonymousIdentity {
        user: "kopiur-console".to_string(),
        groups: vec!["platform".to_string()],
    });

    assert_eq!(
        shown(&cfg),
        [
            "users/kopiur-console",
            "groups/platform",
            "groups/system:authenticated",
        ],
    );
    assert!(
        impersonation_targets(&cfg).iter().all(|t| t.name.is_some()),
        "every anonymous-mode target must be name-scoped: the chart's rules are, \
             and an unnamed review against a resourceNames rule is denied",
    );
}

/// `system:authenticated` is appended to every identity and is never
/// filtered by the allowlist, so a check that omitted it would pass while
/// the first real request was refused for the one group always sent.
#[test]
fn the_always_appended_group_is_checked_even_when_no_groups_are_configured() {
    let mut cfg = config(&[]);
    cfg.auth.mode = AuthMode::AnonymousOnly(AnonymousIdentity {
        user: "solo".to_string(),
        groups: Vec::new(),
    });

    assert_eq!(shown(&cfg), ["users/solo", "groups/system:authenticated"]);
}

/// Header mode cannot close the user set — the proxy asserts whoever
/// authenticated — so the RBAC rule is unscoped and the unnamed question is
/// the right one. A name here would be denied by an unscoped rule's absence
/// of that name... no: it would be *allowed*, which is worse, because it
/// would prove nothing about the arbitrary names actually impersonated.
#[test]
fn header_mode_leaves_the_user_question_unnamed_because_its_grant_is() {
    let mut cfg = config(&[]);
    cfg.auth.mode = AuthMode::Headers {
        user: HeaderName::from_static("x-forwarded-user"),
        groups: Some(HeaderName::from_static("x-forwarded-groups")),
        anonymous_fallback: None,
    };

    assert_eq!(shown(&cfg), ["users", "groups"]);
}

/// An anonymous *fallback* does not close the set: the header can still
/// assert anyone, and the chart's `$anonOnly` guard agrees (it requires an
/// empty `userHeader`).
#[test]
fn an_anonymous_fallback_does_not_make_header_mode_name_scoped() {
    let mut cfg = config(&[]);
    cfg.auth.mode = AuthMode::Headers {
        user: HeaderName::from_static("x-forwarded-user"),
        groups: None,
        anonymous_fallback: Some(AnonymousIdentity {
            user: "guest".to_string(),
            groups: Vec::new(),
        }),
    };

    assert_eq!(shown(&cfg), ["users", "groups"]);
}

// --- the check against the grant ---------------------------------------

/// Does `rule` authorize `target`, by Kubernetes' RBAC semantics?
///
/// The `resourceNames` arm is the whole point. A rule that carries names
/// authorizes ONLY requests naming one of them — an unnamed request is not
/// "less specific and therefore covered", it is simply not matched. Getting
/// this backwards is what shipped.
fn authorizes(rule: &k8s_openapi::api::rbac::v1::PolicyRule, target: &ImpersonationTarget) -> bool {
    let has = |list: &Option<Vec<String>>, want: &str| {
        list.as_ref().is_some_and(|v| v.iter().any(|x| x == want))
    };
    if !rule.verbs.iter().any(|v| v == "impersonate")
        || !has(&rule.api_groups, &target.api_group)
        || !has(&rule.resources, &target.resource)
    {
        return false;
    }
    match (rule.resource_names.as_ref(), target.name.as_ref()) {
        (None, _) => true,
        (Some(names), _) if names.is_empty() => true,
        (Some(names), Some(name)) => names.iter().any(|n| n == name),
        // A named rule cannot answer an unnamed question.
        (Some(_), None) => false,
    }
}

/// Every permission the console checks for must be one the generated role
/// grants — checked under real RBAC semantics, for every mode.
///
/// This is the test that was missing. The console's startup check and
/// xtask's role generator are two halves of one decision, written months
/// apart in different crates, and nothing compared them: the check asked
/// unnamed questions, the generator emitted `resourceNames` for anonymous
/// mode, both had passing unit tests, and the pod never became ready. Any
/// future edit to either half that breaks the pairing fails here instead of
/// in someone's cluster.
#[test]
fn every_checked_impersonation_is_one_the_generated_role_grants() {
    let anon = xtask::rbac::UiAnonymous {
        user: "kopiur-console".to_string(),
        groups: vec!["platform".to_string()],
    };

    let mut anonymous_cfg = config(&["scopes"]);
    anonymous_cfg.auth.mode = AuthMode::AnonymousOnly(AnonymousIdentity {
        user: anon.user.clone(),
        groups: anon.groups.clone(),
    });

    let mut header_cfg = config(&["scopes"]);
    header_cfg.auth.mode = AuthMode::Headers {
        user: HeaderName::from_static("x-forwarded-user"),
        groups: Some(HeaderName::from_static("x-forwarded-groups")),
        anonymous_fallback: None,
    };

    let mut allowlist_cfg = header_cfg.clone();
    allowlist_cfg.auth.allowed_groups =
        Some(["ops", "dev"].iter().map(|g| (*g).to_string()).collect());

    let extras = vec!["scopes".to_string()];
    let allowed = vec!["ops".to_string(), "dev".to_string()];
    let cases: [(&str, &UiConfig, Vec<k8s_openapi::api::rbac::v1::PolicyRule>); 3] = [
        (
            "anonymous-only",
            &anonymous_cfg,
            xtask::rbac::ui_rules(&extras, &[], Some(&anon), true),
        ),
        (
            "header, no allowlist",
            &header_cfg,
            xtask::rbac::ui_rules(&extras, &[], None, true),
        ),
        (
            "header + allowedGroups",
            &allowlist_cfg,
            xtask::rbac::ui_rules(&extras, &allowed, None, true),
        ),
    ];

    for (mode, cfg, rules) in cases {
        for target in impersonation_targets(cfg) {
            assert!(
                rules.iter().any(|rule| authorizes(rule, &target)),
                "in {mode} mode the console checks `impersonate {target}` at startup, but \
                     no generated rule authorizes it — so /readyz would report \
                     impersonation-unavailable forever and Helm would roll the release back. \
                     Rules: {rules:#?}",
            );
        }
    }
}

/// With `allowedGroups` the chart pins the groups rule to the allowlist plus
/// `system:authenticated`, so the check is name-scoped for groups only.
#[test]
fn an_allowlist_closes_the_group_set_but_not_the_user_set() {
    let mut cfg = config(&[]);
    cfg.auth.mode = AuthMode::Headers {
        user: HeaderName::from_static("x-forwarded-user"),
        groups: Some(HeaderName::from_static("x-forwarded-groups")),
        anonymous_fallback: None,
    };
    cfg.auth.allowed_groups = Some(["ops", "dev"].iter().map(|g| (*g).to_string()).collect());

    assert_eq!(
        shown(&cfg),
        [
            "users",
            "groups/dev",
            "groups/ops",
            "groups/system:authenticated",
        ],
    );
}

/// The fan-out addendum 11 asked for: a deployment that forwards extras must
/// be checked for `userextras/<key>` on each one, or a proxy asserting an
/// extra the UI may not impersonate fails every request with a message that
/// points at the wrong permission.
#[test]
fn every_configured_extra_key_becomes_its_own_userextras_subresource() {
    assert_eq!(
        shown(&config(&["scopes", "auth-time"])),
        [
            "users/viewer",
            "groups/system:authenticated",
            // Never name-scoped: the chart emits one unscoped rule per key,
            // because Kubernetes RBAC has no `userextras/*`. And NOT in the
            // core group — that mismatch was the second bug the coupling
            // test below found, so the group is spelled out here.
            "authentication.k8s.io/userextras/scopes",
            "authentication.k8s.io/userextras/auth-time",
        ],
    );
}
