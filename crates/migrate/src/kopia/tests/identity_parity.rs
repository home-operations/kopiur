use super::*;

// --- identity parity with the fork's builder.go (bug-for-bug REQUIRED) ---

#[test]
fn username_parity_with_fork_sanitize_for_identifier() {
    // Plain k8s names pass through.
    assert_eq!(sanitize_username("vs-app"), "vs-app");
    // Dots are DROPPED (not replaced) for usernames.
    assert_eq!(sanitize_username("app.v2"), "appv2");
    // Underscores are KEPT for usernames.
    assert_eq!(sanitize_username("my_app"), "my_app");
    // Leading/trailing '-'/'_' trimmed.
    assert_eq!(sanitize_username("-_app_-"), "app");
    // Empty / all-invalid falls back to the fork's default.
    assert_eq!(sanitize_username(""), FORK_DEFAULT_IDENTITY);
    assert_eq!(sanitize_username("..."), FORK_DEFAULT_IDENTITY);
}

#[test]
fn username_truncates_to_50_after_trim_with_no_retrim() {
    // builder.go order: sanitize+trim FIRST, then validObjectName[:50] with
    // no re-trim — a truncated username may legally end in '-'.
    let name = format!("{}-{}", "a".repeat(49), "b".repeat(10));
    let got = sanitize_username(&name);
    assert_eq!(got.len(), 50);
    assert_eq!(got, format!("{}-", "a".repeat(49)));
    assert!(got.ends_with('-'), "no re-trim after truncation: {got}");
}

#[test]
fn hostname_parity_with_fork_sanitize_for_hostname() {
    assert_eq!(sanitize_hostname("media", "x"), "media");
    // Dots are KEPT for hostnames.
    assert_eq!(sanitize_hostname("ns.prod", "x"), "ns.prod");
    // Underscores map to '-' for hostnames.
    assert_eq!(sanitize_hostname("my_ns", "x"), "my-ns");
    // Hostnames have NO length cap.
    let long = "n".repeat(80);
    assert_eq!(sanitize_hostname(&long, "x"), long);
    // Empty namespace falls back to the sanitized NAME, then the default.
    assert_eq!(sanitize_hostname("", "app.v2"), "app.v2");
    assert_eq!(sanitize_hostname("", ""), FORK_DEFAULT_IDENTITY);
}

#[test]
fn fork_identity_overrides_bypass_sanitization() {
    // The fork uses explicit username/hostname AS-IS — so must we.
    let (u, h) = fork_identity("name", "ns", Some("Weird.User_"), Some("Weird.Host"));
    assert_eq!(u, "Weird.User_");
    assert_eq!(h, "Weird.Host");
    // Defaults: sanitized name@namespace.
    let (u, h) = fork_identity("app.v2", "my_ns", None, None);
    assert_eq!(u, "appv2");
    assert_eq!(h, "my-ns");
    // Empty-string overrides are treated as unset (Go `*s != ""` guard).
    let (u, _) = fork_identity("app", "ns", Some(""), None);
    assert_eq!(u, "app");
}

#[test]
fn fork_sanitized_identity_always_passes_kopiur_validator() {
    // Locks the invariant the gap-hunt flagged: the bug-for-bug builder.go
    // sanitizer can never emit a username/hostname that kopiur's shape validator
    // rejects, so a migrated SnapshotPolicy is never bounced at admission. (Only
    // explicit fork overrides bypass sanitization — those a user must keep clean,
    // exactly as the fork itself required.)
    use kopiur_api::validate::validate_identity_component;
    for (name, ns) in [
        ("vs-app", "media"),
        ("app.v2", "ns.prod"),
        ("my_app", "my_ns"),
        ("-_app_-", ""),
        ("...", "..."),
        (&"a".repeat(80), &"n".repeat(80)),
        ("", ""),
    ] {
        let (u, h) = fork_identity(name, ns, None, None);
        assert!(
            validate_identity_component("username", &u).is_ok(),
            "fork username {u:?} (from {name:?}) must pass the validator"
        );
        assert!(
            validate_identity_component("hostname", &h).is_ok(),
            "fork hostname {h:?} (from {ns:?}/{name:?}) must pass the validator"
        );
    }
}
