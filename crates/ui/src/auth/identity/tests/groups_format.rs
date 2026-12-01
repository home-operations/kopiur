//! Groups header parsing: separators, dedup, and the delimited/JSON/base64-JSON formats.

use super::*;

#[test]
fn groups_come_from_every_occurrence_trimmed_deduped_and_sorted() {
    let id = extract_identity(
        &headers(&[
            (USER_HEADER, "alice"),
            (GROUPS_HEADER, "ops, dev ,,ops"),
            (GROUPS_HEADER, "platform"),
        ]),
        &header_cfg(),
    )
    .expect("identity");

    assert_eq!(
        id.groups,
        vec!["dev", "ops", "platform", SYSTEM_AUTHENTICATED]
    );
}

#[test]
fn system_authenticated_is_never_duplicated_when_the_proxy_already_sent_it() {
    let id = extract_identity(
        &headers(&[
            (USER_HEADER, "alice"),
            (GROUPS_HEADER, "system:authenticated,ops"),
        ]),
        &header_cfg(),
    )
    .expect("identity");

    assert_eq!(id.groups, vec!["ops", SYSTEM_AUTHENTICATED]);
}

#[test]
fn a_custom_separator_is_honoured() {
    let mut cfg = header_cfg();
    cfg.groups_separator = "|".to_string();
    let id = extract_identity(
        &headers(&[(USER_HEADER, "alice"), (GROUPS_HEADER, "ops|dev")]),
        &cfg,
    )
    .expect("identity");

    assert_eq!(id.groups, vec!["dev", "ops", SYSTEM_AUTHENTICATED]);
}

/// The exact value Envoy Gateway's `claimToHeaders` sent for an Authelia
/// `groups` claim of `["Domain Users","Qsync","Admins"]`, as reported.
const ENVOY_GROUPS: &str = "WyJEb21haW4gVXNlcnMiLCJRc3luYyIsIkFkbWlucyJd";

fn format_cfg(format: GroupsFormat) -> AuthConfig {
    let mut cfg = header_cfg();
    cfg.groups_format = format;
    cfg
}

#[test]
fn base64_json_decodes_envoys_encoded_array_claim() {
    let id = extract_identity(
        &headers(&[(USER_HEADER, "kraven"), (GROUPS_HEADER, ENVOY_GROUPS)]),
        &format_cfg(GroupsFormat::Base64Json),
    )
    .expect("identity");
    assert_eq!(
        id.groups,
        vec!["Admins", "Domain Users", "Qsync", SYSTEM_AUTHENTICATED]
    );
}

#[test]
fn base64_json_accepts_url_safe_and_unpadded_encodings() {
    use base64::Engine as _;
    let json = r#"["a>b?","ops"]"#;
    for encoded in [
        base64::engine::general_purpose::STANDARD.encode(json),
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(json),
        base64::engine::general_purpose::URL_SAFE.encode(json),
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json),
    ] {
        let id = extract_identity(
            &headers(&[(USER_HEADER, "alice"), (GROUPS_HEADER, &encoded)]),
            &format_cfg(GroupsFormat::Base64Json),
        )
        .unwrap_or_else(|e| panic!("{encoded}: {e}"));
        assert_eq!(id.groups, vec!["a>b?", "ops", SYSTEM_AUTHENTICATED]);
    }
}

#[test]
fn json_reads_a_plain_array_from_every_occurrence() {
    let id = extract_identity(
        &headers(&[
            (USER_HEADER, "alice"),
            (GROUPS_HEADER, r#"["ops", "dev"]"#),
            (GROUPS_HEADER, r#"["platform"]"#),
        ]),
        &format_cfg(GroupsFormat::Json),
    )
    .expect("identity");
    assert_eq!(
        id.groups,
        vec!["dev", "ops", "platform", SYSTEM_AUTHENTICATED]
    );
}

#[test]
fn a_groups_header_that_does_not_match_its_format_is_refused_naming_the_format() {
    let cases = [
        (GroupsFormat::Base64Json, "not base64 at all!"),
        // Valid base64 of `{"a":1}`: decodes, but is not an array.
        (GroupsFormat::Base64Json, "eyJhIjoxfQ=="),
        (GroupsFormat::Json, "ops,dev"),
        (GroupsFormat::Json, r#"["ops", 1]"#),
    ];
    for (format, value) in cases {
        let err = extract_identity(
            &headers(&[(USER_HEADER, "alice"), (GROUPS_HEADER, value)]),
            &format_cfg(format),
        )
        .unwrap_err();
        assert!(
            matches!(err, AuthError::MalformedGroupsHeader { format: f, .. } if f == format),
            "{format} / {value:?}: {err:?}"
        );
        let message = err.to_string();
        assert!(message.contains(GROUPS_HEADER), "{message}");
        assert!(message.contains("groupsFormat"), "{message}");
    }
}

#[test]
fn decoded_groups_go_through_the_same_checks_as_delimited_ones() {
    use base64::Engine as _;
    let encode = |json: &str| base64::engine::general_purpose::STANDARD.encode(json);

    let err = extract_identity(
        &headers(&[
            (USER_HEADER, "alice"),
            (GROUPS_HEADER, &encode(r#"["ops","system:masters"]"#)),
        ]),
        &format_cfg(GroupsFormat::Base64Json),
    )
    .unwrap_err();
    assert!(
        matches!(err, AuthError::ForbiddenPrincipal { ref principal, .. } if principal == "system:masters"),
        "{err:?}"
    );

    let many: Vec<String> = (0..=MAX_GROUPS).map(|i| format!("g{i}")).collect();
    let err = extract_identity(
        &headers(&[
            (USER_HEADER, "alice"),
            (GROUPS_HEADER, &serde_json::to_string(&many).expect("json")),
        ]),
        &format_cfg(GroupsFormat::Json),
    )
    .unwrap_err();
    assert!(matches!(err, AuthError::TooManyGroups { .. }), "{err:?}");

    let err = extract_identity(
        &headers(&[
            (USER_HEADER, "alice"),
            (GROUPS_HEADER, &encode("[\"a\\nb\"]")),
        ]),
        &format_cfg(GroupsFormat::Base64Json),
    )
    .unwrap_err();
    assert!(
        matches!(err, AuthError::InvalidHeaderValue { .. }),
        "a decoded newline must not reach an Impersonate-Group header: {err:?}"
    );
}

#[test]
fn delimited_never_guesses_but_recognises_envoys_encoding() {
    // No auto-detection: the blob stays one opaque group…
    let id = extract_identity(
        &headers(&[(USER_HEADER, "kraven"), (GROUPS_HEADER, ENVOY_GROUPS)]),
        &header_cfg(),
    )
    .expect("identity");
    assert_eq!(id.groups, vec![ENVOY_GROUPS, SYSTEM_AUTHENTICATED]);
    // …but the misconfiguration is recognisable, so it can be reported.
    assert!(looks_like_base64_json_array(ENVOY_GROUPS));
    assert!(!looks_like_base64_json_array("Admins"));
    assert!(!looks_like_base64_json_array("eyJhIjoxfQ=="));
    assert!(!looks_like_base64_json_array("kopiur-operators"));
}

#[test]
fn groups_removed_by_the_allowlist_are_reported_not_silently_lost() {
    let mut cfg = format_cfg(GroupsFormat::Base64Json);
    cfg.allowed_groups = Some(BTreeSet::from(["Admins".to_string()]));
    let id = extract_identity(
        &headers(&[(USER_HEADER, "kraven"), (GROUPS_HEADER, ENVOY_GROUPS)]),
        &cfg,
    )
    .expect("identity");
    assert_eq!(id.groups, vec!["Admins", SYSTEM_AUTHENTICATED]);
    assert_eq!(id.dropped_groups, vec!["Domain Users", "Qsync"]);

    // No allowlist, nothing dropped.
    let id = extract_identity(
        &headers(&[(USER_HEADER, "kraven"), (GROUPS_HEADER, "ops")]),
        &header_cfg(),
    )
    .expect("identity");
    assert!(id.dropped_groups.is_empty());
}
