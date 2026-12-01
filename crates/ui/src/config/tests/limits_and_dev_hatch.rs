//! Published caps, mover pull secrets, and the dev hatch to an anonymous system identity.

use super::*;

/// The caps `SessionInfo` publishes are the ones this deployment enforces.
///
/// An operator who raised `--max-download-bytes` and got a UI that still
/// pre-refused at the built-in 1 GiB would have configured nothing, and the
/// mismatch would be invisible: the server would happily serve the file the
/// browser refused to ask for.
#[test]
#[serial]
fn the_published_caps_are_the_configured_ones_not_the_defaults() {
    let cfg = resolve(&header_mode(&[
        "--max-download-bytes",
        "12345",
        "--max-manifest-bytes",
        "678",
    ]))
    .expect("the byte caps resolve");
    let limits = WireLimits::from_config(&cfg);
    assert_eq!(limits.download_max_bytes, 12_345);
    assert_eq!(limits.manifest_max_bytes, 678);
    assert_ne!(
        limits.download_max_bytes, DEFAULT_MAX_DOWNLOAD_BYTES as i64,
        "the fixture must differ from the default, or this proves nothing"
    );
    assert_ne!(limits.manifest_max_bytes, DEFAULT_MAX_MANIFEST_BYTES as i64);
}

/// #579: browse-session pods run the mover image, so the console takes the
/// same pull-secret list the chart gives the controller.
#[test]
#[serial]
fn mover_image_pull_secrets_resolve_trimmed_and_deduped() {
    assert_eq!(
        MOVER_IMAGE_PULL_SECRETS_ENV,
        "KOPIUR_MOVER_IMAGE_PULL_SECRETS"
    );
    let cfg = resolve(&header_mode(&[])).expect("defaults resolve");
    assert!(cfg.mover_image_pull_secrets.is_empty());
    let cfg = resolve(&header_mode(&[
        "--mover-image-pull-secrets",
        " global-creds,local-creds,,global-creds",
    ]))
    .expect("pull secrets resolve");
    assert_eq!(
        cfg.mover_image_pull_secrets,
        vec!["global-creds", "local-creds"]
    );
}

/// A cap larger than `i64::MAX` saturates rather than wrapping. Wrapping
/// would publish a NEGATIVE cap, and every file in the table would compare
/// as too large.
#[test]
fn a_cap_beyond_the_wires_range_saturates_downwards() {
    assert_eq!(wire_bytes(u64::MAX), i64::MAX);
    assert_eq!(wire_bytes(0), 0);
    assert_eq!(wire_bytes(DEFAULT_MAX_DOWNLOAD_BYTES), 1024 * 1024 * 1024);
}

/// The debug-build-only escape hatch, and the fact that it is the *only*
/// thing that opens the anonymous `system:` door.
///
/// A release build has no such flag; this test is compiled out with it, and
/// the `case(…)` table above keeps asserting the refusal in both profiles.
#[cfg(debug_assertions)]
#[test]
#[serial]
fn the_dev_hatch_is_the_only_way_to_an_anonymous_system_identity() {
    let smoke: Vec<String> = vec![
        "--anonymous-user".into(),
        "kubernetes-admin".into(),
        "--anonymous-groups".into(),
        SYSTEM_MASTERS.into(),
    ];

    let refused = resolve(&smoke).expect_err("without the hatch this must fail closed");
    assert!(
        matches!(refused, ConfigError::ForbiddenAnonymousGroup { .. }),
        "{refused:?}"
    );

    let mut allowed = smoke;
    allowed.push("--dev-allow-system-groups".into());
    allowed.push("true".into());
    let cfg = resolve(&allowed).expect("the hatch lets a local kind smoke through");
    match &cfg.auth.mode {
        AuthMode::AnonymousOnly(anonymous) => {
            assert_eq!(anonymous.user, "kubernetes-admin");
            assert_eq!(anonymous.groups, vec![SYSTEM_MASTERS.to_string()]);
        }
        AuthMode::Headers { .. } => panic!("no user header must select anonymous-only mode"),
    }
}

/// The hatch is scoped to the anonymous identity: it must not make header
/// mode's deny-list negotiable.
#[cfg(debug_assertions)]
#[test]
#[serial]
fn the_dev_hatch_does_not_touch_header_mode() {
    let cfg = resolve(&header_mode(&["--dev-allow-system-groups", "true"]))
        .expect("header mode still resolves");
    assert!(matches!(cfg.auth.mode, AuthMode::Headers { .. }));
    // Nothing in the resolved config can relax what a proxy may assert:
    // `AuthConfig` carries no such flag, so `extract_identity` cannot read one.
    assert!(crate::auth::identity::is_forbidden_principal(
        SYSTEM_MASTERS
    ));
}
