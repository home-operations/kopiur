//! The boolean-flag and duration parsers.

use super::*;

// --- boolean flags ------------------------------------------------------

/// An empty value for a boolean flag means "unset", so it resolves to that
/// flag's own default — the same convention `--allowed-groups` follows, for
/// the same reason: Helm renders a nulled value as `KOPIUR_UI_CACHE=""`, and
/// clap runs the value parser on the environment before `resolve()` ever
/// sees it, so `default_value_t` cannot rescue an empty string.
///
/// One case per flag, checked through a real parse rather than against
/// `flag_bool` directly: the bug this guards is a parser paired with the
/// wrong default at the declaration, which a direct unit test could not see.
/// `--cache` is the one whose default is `true`, and the one where getting
/// it wrong silently turns the read cache off for every deployment that left
/// `ui.cache` null.
#[test]
#[serial]
fn every_boolean_flag_treats_an_empty_env_var_as_unset() {
    assert!(
        parse(&["--cache", ""]).cache,
        "an empty KOPIUR_UI_CACHE must leave the read cache at its default (on)"
    );
    assert!(!parse(&["--anonymous-fallback", ""]).anonymous_fallback);
    assert!(!parse(&["--acknowledge-no-proxy-secret", ""]).acknowledge_no_proxy_secret);
    #[cfg(debug_assertions)]
    assert!(!parse(&["--dev-allow-system-groups", ""]).dev_allow_system_groups);

    // Every flag's empty-value answer must equal what the flag resolves to
    // when it is absent entirely. That is the whole claim of "empty ==
    // unset", and it is what breaks if a parser is paired with the wrong
    // default.
    let absent = parse(&[]);
    assert_eq!(parse(&["--cache", ""]).cache, absent.cache);
    assert_eq!(
        parse(&["--anonymous-fallback", ""]).anonymous_fallback,
        absent.anonymous_fallback
    );
    assert_eq!(
        parse(&["--acknowledge-no-proxy-secret", ""]).acknowledge_no_proxy_secret,
        absent.acknowledge_no_proxy_secret
    );
}

/// An explicit value still wins over the default, in both directions, and a
/// value that is neither is refused rather than silently defaulted.
#[test]
#[serial]
fn an_explicit_boolean_still_overrides_the_default() {
    assert!(!parse(&["--cache", "false"]).cache);
    assert!(!parse(&["--cache", "0"]).cache);
    assert!(parse(&["--cache", "true"]).cache);
    assert!(parse(&["--anonymous-fallback", "yes"]).anonymous_fallback);

    let rejected = UiArgs::try_parse_from(["kopiur-ui", "--cache", "maybe"])
        .expect_err("a value that is not a boolean must be refused, not defaulted");
    let rendered = rejected.to_string();
    assert!(
        rendered.contains("true/false"),
        "the refusal must name what is accepted, got: {rendered}"
    );
}

#[test]
fn the_flag_parser_answers_an_empty_value_with_its_own_default() {
    assert!(flag_bool::<true>("").expect("empty parses"));
    assert!(!flag_bool::<false>("").expect("empty parses"));
    // The default applies to the empty value ONLY; a spelled-out value is
    // honoured whatever the default is.
    assert!(!flag_bool::<true>("false").expect("false parses"));
    assert!(flag_bool::<false>("true").expect("true parses"));
}

// --- the duration parser -----------------------------------------------

#[test]
fn durations_accept_whole_seconds_minutes_and_hours() {
    for (value, secs) in [
        ("0s", 0),
        ("60s", 60),
        ("300s", 300),
        ("15m", 900),
        ("1h", 3600),
        ("24h", 86_400),
    ] {
        let parsed = parse_duration(SAR_TTL_ENV, value)
            .unwrap_or_else(|e| panic!("'{value}' must parse, got: {e}"));
        assert_eq!(parsed.as_secs(), secs, "{value} must parse to {secs}s");
    }
}

#[test]
fn durations_reject_everything_else() {
    for value in [
        "",
        "15",
        "m",
        "15x",
        "1.5h",
        "-5s",
        "15 m",
        "s15",
        "15sm",
        "1_000s",
        // No overflow surprises: seconds must fit a u64 after scaling.
        "99999999999999999999h",
    ] {
        let err = parse_duration(SESSION_TTL_ENV, value)
            .expect_err(&format!("'{value}' must be rejected"));
        let msg = err.to_string();
        assert!(
            msg.contains(SESSION_TTL_ENV),
            "the message must name the env var, got: {msg}"
        );
    }
}
