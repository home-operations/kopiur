//! How the auth mode, groups format and proxy secret resolve from the environment.

use super::*;

// --- the happy paths ---------------------------------------------------

#[test]
#[serial]
fn header_mode_resolves_with_a_proxy_secret() {
    let secret = TempFile::new("secret", "s3cr3t\n");
    let cfg = resolve(&[
        "--user-header".into(),
        "X-Forwarded-User".into(),
        "--groups-header".into(),
        "X-Forwarded-Groups".into(),
        "--email-header".into(),
        "X-Forwarded-Email".into(),
        "--proxy-secret-file".into(),
        secret.as_str().into(),
        "--allowed-groups".into(),
        " platform , sre ,".into(),
        "--impersonate-extra-keys".into(),
        "scopes".into(),
    ])
    .expect("a header-mode config with a proxy secret must resolve");

    match &cfg.auth.mode {
        AuthMode::Headers {
            user,
            groups,
            anonymous_fallback,
        } => {
            assert_eq!(user.as_str(), "x-forwarded-user");
            assert_eq!(
                groups.as_ref().map(HeaderName::as_str),
                Some("x-forwarded-groups")
            );
            assert_eq!(*anonymous_fallback, None);
        }
        AuthMode::AnonymousOnly(_) => {
            panic!("a configured user header must select header mode")
        }
    }
    assert_eq!(
        cfg.auth.email_header.as_ref().map(HeaderName::as_str),
        Some("x-forwarded-email")
    );
    // Trailing newline trimmed: a Secret written with `echo` carries one,
    // and the constant-time compare is over exact bytes.
    assert_eq!(cfg.auth.proxy_secret.as_deref(), Some(b"s3cr3t".as_slice()));
    // CSV values are trimmed and empties dropped.
    assert_eq!(
        cfg.auth.allowed_groups,
        Some(
            ["platform".to_string(), "sre".to_string()]
                .into_iter()
                .collect()
        )
    );
    assert_eq!(cfg.auth.extra_keys, vec!["scopes".to_string()]);
    assert_eq!(cfg.addr, DEFAULT_ADDR.parse::<SocketAddr>().unwrap());
    assert_eq!(
        cfg.ops_addr,
        DEFAULT_OPS_ADDR.parse::<SocketAddr>().unwrap()
    );
    assert!(cfg.cache_enabled);
    assert_eq!(cfg.session.ttl, Duration::from_secs(15 * 60));
    assert_eq!(cfg.session.ready_timeout, Duration::from_secs(300));
    assert_eq!(cfg.sar_ttl, Duration::from_secs(60));
    assert_eq!(cfg.client_cache.ttl, Duration::from_secs(600));
    assert_eq!(cfg.download_max_bytes, DEFAULT_MAX_DOWNLOAD_BYTES);
    assert_eq!(cfg.download_chunk_timeout, Duration::from_secs(60));
    assert_eq!(cfg.manifest_max_bytes, DEFAULT_MAX_MANIFEST_BYTES);
    assert_eq!(cfg.snapshot_list_cap, DEFAULT_SNAPSHOT_LIST_CAP);
    assert_eq!(cfg.tls, None);
    assert!(cfg.cors_origins.is_empty());
}

#[test]
#[serial]
fn anonymous_only_mode_resolves_without_a_proxy_secret() {
    // No user header ⇒ no trust boundary to protect, so the proxy-secret
    // rule does not apply.
    let cfg = resolve(&[
        "--anonymous-user".into(),
        "viewer".into(),
        "--anonymous-groups".into(),
        "readers,system:authenticated".into(),
    ])
    .expect("anonymous-only mode must resolve without a proxy secret");

    match &cfg.auth.mode {
        AuthMode::AnonymousOnly(anon) => {
            assert_eq!(anon.user, "viewer");
            assert_eq!(
                anon.groups,
                vec!["readers".to_string(), ALLOWED_SYSTEM_IDENTITY.to_string()]
            );
        }
        AuthMode::Headers { .. } => panic!("no user header must select anonymous-only mode"),
    }
    assert_eq!(cfg.auth.proxy_secret, None);
}

#[test]
#[serial]
fn the_anonymous_fallback_is_opt_in_and_carried_on_the_mode() {
    let cfg = resolve(&header_mode(&[
        "--anonymous-user",
        "viewer",
        "--anonymous-fallback",
        "true",
    ]))
    .expect("header mode with an explicit fallback must resolve");

    match &cfg.auth.mode {
        AuthMode::Headers {
            anonymous_fallback, ..
        } => assert_eq!(
            anonymous_fallback.as_ref().map(|a| a.user.as_str()),
            Some("viewer")
        ),
        AuthMode::AnonymousOnly(_) => panic!("a user header must select header mode"),
    }

    // Without the flag the anonymous identity is configured but inert.
    let cfg = resolve(&header_mode(&["--anonymous-user", "viewer"]))
        .expect("header mode without the fallback flag must resolve");
    match &cfg.auth.mode {
        AuthMode::Headers {
            anonymous_fallback, ..
        } => assert_eq!(*anonymous_fallback, None),
        AuthMode::AnonymousOnly(_) => panic!("a user header must select header mode"),
    }
}

#[test]
#[serial]
fn the_groups_format_defaults_to_delimited_and_accepts_the_charts_spelling() {
    let cfg = resolve(&header_mode(&[])).expect("default config");
    assert_eq!(cfg.auth.groups_format, GroupsFormat::Delimited);

    for (spelling, want) in [
        ("delimited", GroupsFormat::Delimited),
        ("json", GroupsFormat::Json),
        // The Helm value is camelCase; the kebab form is accepted too.
        ("base64Json", GroupsFormat::Base64Json),
        ("base64-json", GroupsFormat::Base64Json),
    ] {
        let cfg = resolve(&header_mode(&["--groups-format", spelling]))
            .unwrap_or_else(|e| panic!("{spelling}: {e}"));
        assert_eq!(cfg.auth.groups_format, want, "{spelling}");
    }

    assert!(
        UiArgs::try_parse_from(["kopiur-ui", "--groups-format", "base64"]).is_err(),
        "an unknown format is a startup error, not a silent default"
    );
}

/// An EMPTY allowed-group list still means "unset" — the repo-wide
/// convention, because a chart renders a nulled value as `""`. Only a
/// non-empty value that names no group is the typo worth refusing.
#[test]
#[serial]
fn an_empty_allowed_groups_value_means_unset_not_a_typo() {
    let cfg = resolve(&header_mode(&["--allowed-groups", ""]))
        .expect("an empty allowed-groups value must resolve as unset");
    assert_eq!(cfg.auth.allowed_groups, None);
}

#[test]
#[serial]
fn an_empty_proxy_secret_file_is_no_secret_at_all() {
    // A zero-byte (or whitespace-only) Secret key would otherwise
    // authenticate any caller sending an empty token header.
    let empty = TempFile::new("empty-secret", "  \n");
    let err = resolve(&[
        "--user-header".into(),
        "X-Forwarded-User".into(),
        "--proxy-secret-file".into(),
        empty.as_str().into(),
    ])
    .expect_err("an empty proxy secret must be refused");
    assert!(
        matches!(err, ConfigError::ProxySecretRequired),
        "got {err:?}"
    );
}

#[test]
#[serial]
fn the_debug_rendering_never_leaks_the_proxy_secret() {
    let secret = TempFile::new("debug-secret", "hunter2");
    let cfg = resolve(&[
        "--user-header".into(),
        "X-Forwarded-User".into(),
        "--proxy-secret-file".into(),
        secret.as_str().into(),
    ])
    .expect("must resolve");

    let rendered = format!("{cfg:?}");
    assert!(
        !rendered.contains("hunter2") && !rendered.contains("104, 117, 110"),
        "the startup config log must not carry the proxy secret, got: {rendered}"
    );
    assert!(rendered.contains("<redacted>"), "got: {rendered}");
}
