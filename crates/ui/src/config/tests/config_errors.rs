//! Every ConfigError variant names the env var to change.

use super::*;

// --- every ConfigError variant -----------------------------------------

#[test]
#[serial]
fn every_fail_closed_rule_names_the_env_var_to_change() {
    /// One row of the fail-closed table.
    struct Case {
        /// What the row is checking, for the failure message.
        what: &'static str,
        /// The flags to resolve.
        args: Vec<String>,
        /// Whether the error is the variant this row expects.
        expected: fn(&ConfigError) -> bool,
        /// Substrings the rendered message must carry — always at least the
        /// env var an operator has to change.
        names: Vec<&'static str>,
    }

    /// Build a row. A constructor rather than a struct literal so the table
    /// below stays readable at a glance.
    fn case(
        what: &'static str,
        args: Vec<String>,
        expected: fn(&ConfigError) -> bool,
        names: Vec<&'static str>,
    ) -> Case {
        Case {
            what,
            args,
            expected,
            names,
        }
    }

    let cases: Vec<Case> = vec![
        case(
            "neither a header nor an anonymous user",
            vec![],
            |e| matches!(e, ConfigError::NoIdentitySource),
            vec![USER_HEADER_ENV, ANONYMOUS_USER_ENV],
        ),
        case(
            "the user header is an impersonation header",
            vec![
                "--user-header".into(),
                "Impersonate-User".into(),
                "--acknowledge-no-proxy-secret".into(),
                "true".into(),
            ],
            |e| matches!(e, ConfigError::ReservedHeaderName { header } if header == "impersonate-user"),
            vec![USER_HEADER_ENV, "impersonate-user"],
        ),
        case(
            "the user header is Authorization",
            vec![
                "--user-header".into(),
                "Authorization".into(),
                "--acknowledge-no-proxy-secret".into(),
                "true".into(),
            ],
            |e| matches!(e, ConfigError::ReservedHeaderName { header } if header == "authorization"),
            vec![USER_HEADER_ENV, "authorization"],
        ),
        case(
            "the groups header is Cookie",
            header_mode(&["--groups-header", "Cookie"]),
            |e| matches!(e, ConfigError::ReservedHeaderName { header } if header == "cookie"),
            vec![GROUPS_HEADER_ENV, "cookie"],
        ),
        case(
            "the user header is not a legal header name",
            vec!["--user-header".into(), "X Forwarded User".into()],
            |e| matches!(e, ConfigError::InvalidHeaderName { header, .. } if header == "X Forwarded User"),
            vec![USER_HEADER_ENV],
        ),
        case(
            "header mode with no proxy secret and no acknowledgement",
            vec!["--user-header".into(), "X-Forwarded-User".into()],
            |e| matches!(e, ConfigError::ProxySecretRequired),
            vec![PROXY_SECRET_FILE_ENV, ACKNOWLEDGE_NO_PROXY_SECRET_ENV],
        ),
        case(
            "the proxy secret file does not exist",
            vec![
                "--user-header".into(),
                "X-Forwarded-User".into(),
                "--proxy-secret-file".into(),
                "/nonexistent/kopiur-ui-proxy-secret".into(),
            ],
            |e| matches!(e, ConfigError::ProxySecretUnreadable { .. }),
            vec![PROXY_SECRET_FILE_ENV, "/nonexistent/kopiur-ui-proxy-secret"],
        ),
        case(
            "the anonymous fallback has no identity to fall back to",
            header_mode(&["--anonymous-fallback", "true"]),
            |e| matches!(e, ConfigError::AnonymousWithoutUser),
            vec![ANONYMOUS_FALLBACK_ENV, ANONYMOUS_USER_ENV],
        ),
        case(
            "an anonymous group is system:masters",
            vec![
                "--anonymous-user".into(),
                "viewer".into(),
                "--anonymous-groups".into(),
                SYSTEM_MASTERS.into(),
            ],
            |e| matches!(e, ConfigError::ForbiddenAnonymousGroup { group } if group == SYSTEM_MASTERS),
            vec![ANONYMOUS_GROUPS_ENV, SYSTEM_MASTERS],
        ),
        case(
            "an anonymous group is another system: group",
            vec![
                "--anonymous-user".into(),
                "viewer".into(),
                "--anonymous-groups".into(),
                "system:nodes".into(),
            ],
            |e| matches!(e, ConfigError::ForbiddenAnonymousGroup { group } if group == "system:nodes"),
            vec![ANONYMOUS_GROUPS_ENV, "system:nodes"],
        ),
        case(
            "the anonymous user itself is a system: identity",
            vec!["--anonymous-user".into(), "system:anonymous".into()],
            |e| matches!(e, ConfigError::ForbiddenAnonymousGroup { group } if group == "system:anonymous"),
            vec![ANONYMOUS_USER_ENV, "system:anonymous"],
        ),
        case(
            "the bind address is not host:port",
            {
                let mut v = header_mode(&["--addr", "8090"]);
                v.push("--groups-separator".into());
                v.push(",".into());
                v
            },
            |e| matches!(e, ConfigError::InvalidAddr { name, .. } if *name == ADDR_ENV),
            vec![ADDR_ENV, "8090"],
        ),
        case(
            "the ops address is not host:port",
            header_mode(&["--ops-addr", "not-an-address"]),
            |e| matches!(e, ConfigError::InvalidAddr { name, .. } if *name == OPS_ADDR_ENV),
            vec![OPS_ADDR_ENV, "not-an-address"],
        ),
        case(
            "a duration has no unit",
            header_mode(&["--session-ttl", "15"]),
            |e| matches!(e, ConfigError::InvalidDuration { name, .. } if *name == SESSION_TTL_ENV),
            vec![SESSION_TTL_ENV, "15"],
        ),
        case(
            "a duration uses an unsupported unit",
            header_mode(&["--sar-ttl", "60ms"]),
            |e| matches!(e, ConfigError::InvalidDuration { name, .. } if *name == SAR_TTL_ENV),
            vec![SAR_TTL_ENV, "60ms"],
        ),
        case(
            "the allowed-group list is separators only",
            header_mode(&["--allowed-groups", ","]),
            |e| matches!(e, ConfigError::InvalidAllowedGroups { value } if value == ","),
            vec![ALLOWED_GROUPS_ENV],
        ),
        case(
            "the allowed-group list is whitespace and separators",
            header_mode(&["--allowed-groups", " , , "]),
            |e| matches!(e, ConfigError::InvalidAllowedGroups { value } if value == " , , "),
            vec![ALLOWED_GROUPS_ENV],
        ),
    ];

    for Case {
        what,
        args,
        expected,
        names,
    } in cases
    {
        let err = resolve(&args).expect_err(&format!("{what}: must be refused"));
        assert!(expected(&err), "{what}: wrong variant, got {err:?}");
        let msg = err.to_string();
        for needle in names {
            assert!(
                msg.contains(needle),
                "{what}: message must name '{needle}', got: {msg}"
            );
        }
    }
}
