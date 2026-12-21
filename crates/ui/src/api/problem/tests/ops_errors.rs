//! How every OpsError kind becomes a complete, UI-safe problem: status, type, what/why/fix.

use super::*;

#[test]
fn every_ops_error_kind_maps_to_its_status_and_type() {
    let expected = [
        (OpsErrorKind::Forbidden, 403, "forbidden"),
        (OpsErrorKind::NotFound, 404, "not-found"),
        (OpsErrorKind::KindNotInstalled, 503, "kind-not-installed"),
        (OpsErrorKind::Admission, 422, "admission"),
        (OpsErrorKind::Invalid, 400, "invalid"),
        (OpsErrorKind::Conflict, 409, "conflict"),
        (OpsErrorKind::Timeout, 504, "timeout"),
        (OpsErrorKind::Upstream, 502, "upstream"),
        (OpsErrorKind::Internal, 500, "internal"),
    ];
    assert_eq!(expected.len(), EVERY_KIND.len());

    for (kind, status, slug) in expected {
        let error = sample(kind);
        assert_eq!(
            error.kind(),
            kind,
            "the fixture must have the kind it claims"
        );
        let api = ApiError::from(error);
        assert_eq!(api.0.status, status, "{slug}");
        assert_eq!(api.0.r#type, format!("{PROBLEM_TYPE_PREFIX}{slug}"));
    }
}

#[test]
fn every_kind_produces_a_complete_actionable_problem() {
    for kind in EVERY_KIND {
        let api = ApiError::from(sample(*kind));
        let p = &api.0;
        assert!(!p.title.is_empty(), "{kind:?}");
        assert!(!p.detail.is_empty(), "{kind:?}");
        assert!(!p.what.is_empty(), "{kind:?}");
        assert!(!p.why.is_empty(), "{kind:?} must never render an empty why");
        assert!(!p.fix.is_empty(), "{kind:?} must always say what to do");
        assert!(
            !p.fix.contains("Fix:"),
            "{kind:?} fix must be the remediation, not the label: {}",
            p.fix
        );
    }
}

#[test]
fn a_forbidden_names_the_ui_roles_and_keeps_the_apiserver_text() {
    let api = ApiError::from(sample(OpsErrorKind::Forbidden));

    assert_eq!(
        api.0.fix,
        "ask a cluster admin to bind kopiur-ui-user, kopiur-ui-editor or kopiur-ui-viewer \
             to your user or group"
    );
    assert!(
        !api.0.fix.contains("kubeconfig"),
        "the CLI's remediation is meaningless in a browser: {}",
        api.0.fix
    );
    assert!(
        api.0.why.contains("cannot list resource"),
        "the apiserver's own words must survive into why: {}",
        api.0.why
    );
    assert_eq!(api.0.kube_reason.as_deref(), Some("Forbidden"));
}

#[test]
fn the_two_cli_flag_remediations_are_rewritten_for_the_ui() {
    let api = ApiError::from(OpsError::UnknownPolicyRepository {
        given: "store".to_string(),
        policy: "nightly".to_string(),
        valid: "primary, offsite".to_string(),
    });
    assert_eq!(
        api.0.fix,
        "choose one of the policy's repositories in the request"
    );
    assert!(!api.0.fix.contains("--repository"));

    let api = ApiError::from(OpsError::AmbiguousTarget {
        what: "two replications named nightly".to_string(),
        candidates: "SnapshotReplication/nightly, RepositoryReplication/nightly".to_string(),
    });
    assert_eq!(
        api.0.fix,
        "set `kind` in the request body to `RepositoryReplication` or `SnapshotReplication`"
    );
    assert!(!api.0.fix.contains("positional"));
    assert!(
        !api.0.fix.contains("--kind"),
        "a browser cannot pass a CLI flag"
    );
}

#[test]
fn a_session_that_cannot_load_its_credentials_names_the_setting_not_a_flag() {
    let refused = |blocked_by| {
        ApiError::from(OpsError::CredsOutsideSessionNamespace {
            secret: "kopia-rustfs-creds".to_string(),
            secret_namespace: "kopiur".to_string(),
            session_namespace: "vaultwarden".to_string(),
            blocked_by,
        })
    };
    let owner = refused(ProjectionBlock::OwnerNotAllowed {
        repository: "rustfs".to_string(),
    });
    assert_eq!(
        owner.0.fix,
        "set `spec.credentialProjection.allowed: true` on the ClusterRepository, so the \
             operator copies its credentials for the session as it does for backups; or turn \
             `spec.credentialProjection.enabled` off on the SnapshotPolicy, create the \
             credential Secret in the snapshot's namespace yourself, and browse a snapshot it \
             takes after that"
    );
    let namespaced = refused(ProjectionBlock::NotAClusterRepository);
    assert_eq!(
        namespaced.0.fix,
        "keep the Repository and its credential Secret in the snapshot's namespace; or turn \
             `spec.credentialProjection.enabled` off on the SnapshotPolicy, create the credential \
             Secret in the snapshot's namespace yourself, and browse a snapshot it takes after \
             that"
    );
    for api in [owner, namespaced] {
        assert!(!api.0.fix.contains("--local"), "{}", api.0.fix);
        assert!(
            api.0.what.contains("kopiur"),
            "the what still names where the Secret is: {}",
            api.0.what
        );
    }
}

#[test]
fn a_messages_own_remediation_is_reused_when_it_is_ui_safe() {
    let api = ApiError::from(sample(OpsErrorKind::NotFound));
    assert!(
        api.0.fix.starts_with("check the name and namespace"),
        "the shared message already says what to do: {}",
        api.0.fix
    );
}

#[test]
fn a_message_with_a_leading_clause_splits_on_the_colon() {
    let api = ApiError::from(sample(OpsErrorKind::Admission));
    assert_eq!(api.0.what, "an admission webhook rejected this object");
    assert!(
        api.0.why.contains("policyRef is immutable"),
        "{}",
        api.0.why
    );
}

#[test]
fn a_message_with_no_colon_splits_on_the_sentence() {
    let api = ApiError::from(sample(OpsErrorKind::Timeout));
    assert_eq!(
        api.0.what,
        "timed out after 5m waiting for Snapshot prod/nightly-1."
    );
    assert!(
        api.0.why.starts_with("It is still running"),
        "{}",
        api.0.why
    );
}

#[test]
fn a_single_sentence_message_takes_its_why_from_the_failure_class() {
    let api = ApiError::from(sample(OpsErrorKind::NotFound));
    assert_eq!(
        api.0.what,
        "Repository \"backups\" not found in namespace prod"
    );
    assert_eq!(api.0.why, mapping(OpsErrorKind::NotFound).why);
}

#[test]
fn a_non_apiserver_failure_carries_no_kube_reason() {
    assert_eq!(
        ApiError::from(sample(OpsErrorKind::Timeout)).0.kube_reason,
        None
    );
    assert_eq!(
        ApiError::from(sample(OpsErrorKind::KindNotInstalled))
            .0
            .kube_reason
            .as_deref(),
        Some("NotFound")
    );
}

/// The X-2 refusal is a validation error, not an admission denial: a 400
/// `invalid`, with the validator's own `Fix:` split into `fix`.
#[test]
fn a_policy_validation_refusal_is_a_400_with_its_own_fix() {
    let source = kopiur_api::error::ValidationError::InvalidFieldValue {
        field: "pvcSelector.namespaceSelector.matchNames".to_string(),
        reason: "asks for namespace(s) [\"other\"], but a mover Pod can only mount PVCs in \
                 its own namespace. Fix: use one SnapshotPolicy per namespace"
            .to_string(),
    };
    let api = ApiError::from(OpsError::PolicyInvalid {
        policy: "nightly".to_string(),
        namespace: "media".to_string(),
        source: Box::new(source),
    });
    assert_eq!(api.0.status, 400);
    assert_eq!(api.0.r#type, "urn:kopiur:problem:invalid");
    assert_eq!(api.0.fix, "use one SnapshotPolicy per namespace");
    assert!(
        api.0
            .what
            .contains("SnapshotPolicy nightly in namespace media"),
        "{}",
        api.0.what
    );
    assert!(
        !api.0.detail.contains("admission webhook"),
        "{}",
        api.0.detail
    );

    // A validation message without a `Fix:` still gets a remediation.
    let bare = ApiError::from(OpsError::PolicyInvalid {
        policy: "nightly".to_string(),
        namespace: "media".to_string(),
        source: Box::new(kopiur_api::error::ValidationError::InvalidFieldValue {
            field: "spec.sources[].pvcSelector".to_string(),
            reason: "is malformed".to_string(),
        }),
    });
    assert!(
        bare.0.fix.contains("correct the SnapshotPolicy's sources"),
        "{}",
        bare.0.fix
    );
}
