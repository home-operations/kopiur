use super::*;

fn cred_row(name: &str, probe: SecretProbe, evidence: ConnectEvidence) -> CredentialRow {
    CredentialRow {
        repository: FindingTarget {
            kind: FindingKind::Repository,
            namespace: None,
            name: "nas".into(),
        },
        namespace: Some("media".into()),
        name: name.into(),
        probe,
        evidence,
        fix: CREATE_SECRET_FIX,
    }
}

#[test]
fn credentials_all_present_pass_with_nothing_to_add() {
    let result = credentials_outcome(&[
        cred_row("pw", SecretProbe::Present, ConnectEvidence::None),
        cred_row("s3", SecretProbe::Present, ConnectEvidence::None),
    ]);
    assert!(matches!(result.outcome, Outcome::Pass));
    assert!(result.denied.is_empty());
    assert_eq!(result.note, None);
}

/// The one exception to Pass + denial → NotPermitted: the caller could not
/// read the Secret, the controller connected with it. Still a Pass, and it
/// still says the read was denied.
#[test]
fn a_denied_secret_the_controller_connected_with_passes_and_says_so() {
    let result = credentials_outcome(&[cred_row("pw", SecretProbe::Denied, covered())]);
    assert!(matches!(result.outcome, Outcome::Pass), "{result:?}");
    assert_eq!(result.denied, vec![secrets_denial()]);
    assert_eq!(
        result.note.as_deref(),
        Some(
            "Secret media/pw is not readable by you; the controller connected with it \
                 (Repository/nas Ready since 2026-06-11T11:00:00+00:00)"
        )
    );

    // No dated Ready condition: the note makes no claim about when.
    let undated = credentials_outcome(&[cred_row(
        "pw",
        SecretProbe::Denied,
        ConnectEvidence::Connected { ready_since: None },
    )]);
    assert_eq!(
        undated.note.as_deref(),
        Some("Secret media/pw is not readable by you; the controller connected with it")
    );

    // Several: one sentence, one denial per namespace.
    let several = credentials_outcome(&[
        cred_row("pw", SecretProbe::Denied, covered()),
        cred_row("pw2", SecretProbe::Denied, covered()),
    ]);
    assert!(matches!(several.outcome, Outcome::Pass));
    assert_eq!(several.denied, vec![secrets_denial()]);
    assert_eq!(
        several.note.as_deref(),
        Some("2 Secrets are not readable by you; the controller connected with each")
    );
}

#[test]
fn a_denied_secret_without_evidence_is_not_permitted() {
    // No evidence at all.
    let bare = credentials_outcome(&[cred_row("pw", SecretProbe::Denied, ConnectEvidence::None)]);
    assert_eq!(bare.outcome.severity(), Severity::NotPermitted);
    assert_eq!(bare.denied, vec![secrets_denial()]);
    assert_eq!(
        bare.note.as_deref(),
        Some("Secret media/pw was not checked")
    );

    // The password Secret is covered, the backend-auth Secret is not: one
    // unproven Secret is enough.
    let partial = credentials_outcome(&[
        cred_row("pw", SecretProbe::Denied, covered()),
        cred_row("s3", SecretProbe::Denied, ConnectEvidence::None),
    ]);
    assert_eq!(partial.outcome.severity(), Severity::NotPermitted);
    assert_eq!(
        partial.note.as_deref(),
        Some("Secret media/s3 was not checked"),
        "only the Secret nothing vouches for is named"
    );
}

#[test]
fn a_missing_secret_fails_and_an_unreadable_one_warns_whatever_else_was_denied() {
    let missing = credentials_outcome(&[
        cred_row("pw", SecretProbe::Missing, ConnectEvidence::None),
        cred_row("s3", SecretProbe::Denied, covered()),
        cred_row(
            "x",
            SecretProbe::Unreadable("500 InternalError".into()),
            covered(),
        ),
    ]);
    let (what, ..) = fail_parts(&missing.outcome);
    assert_eq!(
        what,
        "1 missing credential Secret(s): Repository/nas: secret media/pw not found"
    );
    assert_eq!(
        missing.denied,
        vec![secrets_denial()],
        "a Fail keeps the denial"
    );

    let mut no_namespace = cred_row("pw", SecretProbe::Missing, ConnectEvidence::None);
    no_namespace.repository = FindingTarget {
        kind: FindingKind::ClusterRepository,
        namespace: None,
        name: "shared".into(),
    };
    no_namespace.namespace = None;
    let (what, ..) = fail_parts(&credentials_outcome(&[no_namespace]).outcome);
    assert_eq!(
        what,
        "1 missing credential Secret(s): ClusterRepository/shared: secret \"pw\" has no \
             namespace (set one on the ClusterRepository's reference)"
    );

    let unreadable = credentials_outcome(&[
        cred_row(
            "pw",
            SecretProbe::Unreadable("500 InternalError".into()),
            covered(),
        ),
        cred_row("s3", SecretProbe::Denied, covered()),
    ]);
    let Outcome::Warn(msg) = &unreadable.outcome else {
        panic!("an unreadable Secret must warn, got {unreadable:?}");
    };
    assert_eq!(
        msg,
        "could not verify 1 secret(s): media/pw: 500 InternalError"
    );
    assert_eq!(
        unreadable.denied,
        vec![secrets_denial()],
        "a Warn keeps the denial"
    );
    assert_eq!(unreadable.note, None);
}

#[test]
fn connect_evidence_needs_ready_the_current_generation_and_a_recorded_credential() {
    assert_eq!(
        connect_evidence(&repo_connected(ready_status(), 3, false)),
        covered()
    );

    // Each condition, removed on its own, removes the evidence.
    let mut not_ready = ready_status();
    not_ready["phase"] = "Degraded".into();
    let mut stale = ready_status();
    stale["observedGeneration"] = 2.into();
    let mut never_connected = ready_status();
    never_connected
        .as_object_mut()
        .unwrap()
        .remove("resolvedCredentialVersion");
    let mut unobserved = ready_status();
    unobserved
        .as_object_mut()
        .unwrap()
        .remove("observedGeneration");
    for (why, status) in [
        ("not Ready", not_ready),
        ("spec changed since", stale),
        ("no credential version recorded", never_connected),
        ("no observedGeneration", unobserved),
        ("no status", serde_json::json!({})),
    ] {
        assert_eq!(
            connect_evidence(&repo_connected(status, 3, false)),
            ConnectEvidence::None,
            "{why}"
        );
    }
    // A suspended repository stamps observedGeneration without connecting.
    assert_eq!(
        connect_evidence(&repo_connected(ready_status(), 3, true)),
        ConnectEvidence::None
    );

    // An undated or False Ready condition gives evidence with no time.
    let mut undated = ready_status();
    undated["conditions"] = serde_json::json!([]);
    assert_eq!(
        connect_evidence(&repo_connected(undated, 3, false)),
        ConnectEvidence::Connected { ready_since: None }
    );
}

#[test]
fn secret_evidence_needs_the_secret_to_be_the_one_the_connect_loaded() {
    assert_eq!(
        secret_evidence(covered(), Some("media"), Some("media")),
        covered()
    );
    assert_eq!(
        secret_evidence(covered(), Some("vault"), Some("media")),
        ConnectEvidence::None,
        "a Secret of the same name in another namespace is another object"
    );
    assert_eq!(
        secret_evidence(covered(), None, Some("media")),
        ConnectEvidence::None
    );
    assert_eq!(
        secret_evidence(covered(), Some("media"), None),
        ConnectEvidence::None
    );
    assert_eq!(
        secret_evidence(covered(), None, None),
        ConnectEvidence::None
    );
    assert_eq!(
        secret_evidence(ConnectEvidence::None, Some("media"), Some("media")),
        ConnectEvidence::None,
        "no repository evidence, nothing to pass on"
    );
}

/// A namespaced Repository's mover Job loads both Secrets from the
/// repository's namespace: both are covered.
#[test]
fn a_namespaced_repository_covers_both_of_its_secrets() {
    assert_eq!(
        credential_targets(&s3_repo(), None),
        vec![
            target(Some("media"), "kopia-pw", SecretRole::Password, covered()),
            target(Some("media"), "s3-keys", SecretRole::BackendAuth, covered()),
        ]
    );
}

/// The issue reporter's shape: an S3 ClusterRepository with both Secrets
/// in the operator's namespace. The bootstrap Job ran there and loaded
/// both: both are covered.
#[test]
fn a_cluster_repository_covers_an_auth_secret_in_the_password_secrets_namespace() {
    let repo = s3_cluster_repo(Some("kopiur-system"), Some("kopiur-system"));
    assert_eq!(
        connect_namespace(&repo, None).as_deref(),
        Some("kopiur-system")
    );
    assert_eq!(
        credential_targets(&repo, None),
        vec![
            target(
                Some("kopiur-system"),
                "kopia-pw",
                SecretRole::Password,
                covered()
            ),
            target(
                Some("kopiur-system"),
                "s3-keys",
                SecretRole::BackendAuth,
                covered()
            ),
        ]
    );
}

/// The bootstrap loads the auth Secret by name from the PASSWORD Secret's
/// namespace, whatever the auth reference says. So an auth reference naming
/// another namespace points at an object no connect loaded: not covered.
#[test]
fn a_cluster_repository_does_not_cover_an_auth_secret_in_another_namespace() {
    let repo = s3_cluster_repo(Some("kopiur-system"), Some("vault"));
    assert_eq!(
        credential_targets(&repo, None),
        vec![
            target(
                Some("kopiur-system"),
                "kopia-pw",
                SecretRole::Password,
                covered()
            ),
            target(
                Some("vault"),
                "s3-keys",
                SecretRole::BackendAuth,
                ConnectEvidence::None
            ),
        ]
    );
}

/// An in-process filesystem repository has one Secret, the password, and
/// the controller read it itself.
#[test]
fn an_in_process_filesystem_repository_has_only_its_password_secret() {
    let repo = repo_connected(ready_status(), 3, false);
    assert!(repo.backend.connects_in_process());
    assert_eq!(
        credential_targets(&repo, None),
        vec![target(
            Some("media"),
            "creds",
            SecretRole::Password,
            covered()
        )]
    );
    // With a volume it bootstraps in a mover Job instead.
    assert!(!s3_repo().backend.connects_in_process());
}

/// A ClusterRepository password reference with no namespace is read from
/// the operator's namespace, as the controller does. Doctor used to fail
/// it outright on a working repository.
#[test]
fn a_cluster_password_reference_without_a_namespace_defaults_to_the_operators() {
    let repo = s3_cluster_repo(None, Some("kopiur-system"));
    assert_eq!(
        credential_targets(&repo, Some("kopiur-system")),
        vec![
            target(
                Some("kopiur-system"),
                "kopia-pw",
                SecretRole::Password,
                covered()
            ),
            target(
                Some("kopiur-system"),
                "s3-keys",
                SecretRole::BackendAuth,
                covered()
            ),
        ]
    );
    // The operator's namespace is not known: no namespace, and no evidence.
    let unknown = credential_targets(&repo, None);
    assert_eq!(
        unknown[0],
        target(
            None,
            "kopia-pw",
            SecretRole::Password,
            ConnectEvidence::None
        )
    );
    assert_eq!(unknown[1].evidence, ConnectEvidence::None);

    // A backend-auth reference has no such default in the controller, so
    // doctor gives it none either.
    let no_auth_ns = credential_targets(
        &s3_cluster_repo(Some("kopiur-system"), None),
        Some("kopiur-system"),
    );
    assert_eq!(
        no_auth_ns[1],
        target(
            None,
            "s3-keys",
            SecretRole::BackendAuth,
            ConnectEvidence::None
        )
    );
}

/// A kopia server repository has one credential, its login password, which
/// defaults to the operator's namespace on a `ClusterRepository` like a
/// repository password does.
#[test]
fn a_kopia_server_repository_is_checked_for_its_login_secret() {
    let repo: ClusterRepository = serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "ClusterRepository",
        "metadata": { "name": "remote" },
        "spec": {
            "backend": { "kopiaServer": {
                "url": "https://kopia:51515",
                "login": { "username": "u", "hostname": "h",
                           "passwordSecretRef": { "name": "login" } },
            } },
            "allowedNamespaces": { "all": true }
        },
    }))
    .expect("cluster repository fixture");
    assert_eq!(
        credential_targets(&summarize_repository(&repo), Some("kopiur-system")),
        [target(
            Some("kopiur-system"),
            "login",
            SecretRole::Password,
            ConnectEvidence::None
        )]
    );
}
