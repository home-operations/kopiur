//! `classify_kube`: each apiserver failure class maps to a what/why/fix
//! message naming the verb, the resource and the way out.

use super::*;

#[test]
fn forbidden_message_names_verb_resource_and_fix() {
    let err = classify_kube(
        "patch",
        "SnapshotPolicy",
        "snapshotpolicies",
        Some("media"),
        Some("nightly"),
        api_err(403),
    );
    let msg = err.to_string();
    assert!(
        msg.contains("cannot patch snapshotpolicies in namespace media"),
        "{msg}"
    );
    assert!(msg.contains("grant `patch` on `snapshotpolicies`"), "{msg}");
    assert!(msg.contains("RBAC"), "{msg}");
}

#[test]
fn collection_404_maps_to_missing_crds_with_install_fix() {
    let err = classify_kube(
        "list",
        "Snapshot",
        "snapshots",
        None,
        None,
        kube::Error::Api(
            kube::core::Status::failure(
                "the server could not find the requested resource",
                "NotFound",
            )
            .with_code(404)
            .boxed(),
        ),
    );
    let msg = err.to_string();
    assert!(
        msg.contains("does not know the Snapshot resource type"),
        "{msg}"
    );
    assert!(msg.contains("install kopiur"), "{msg}");
    assert!(msg.contains("deploy/crds"), "{msg}");
}

#[test]
fn not_found_message_offers_a_listing_command() {
    let err = OpsError::NotFound {
        kind: "SnapshotSchedule",
        plural: "snapshotschedules",
        name: "nightly".into(),
        scope: scope_suffix(Some("media")),
        scope_flag: " -n media".into(),
    };
    let msg = err.to_string();
    assert!(
        msg.contains("SnapshotSchedule \"nightly\" not found in namespace media"),
        "{msg}"
    );
    assert!(
        msg.contains("kubectl get snapshotschedules -n media"),
        "{msg}"
    );
}

#[test]
fn object_level_404_maps_to_not_found_even_from_patch() {
    // The object vanished between GET and PATCH: the message names the
    // object, so this must be NotFound — never "CRDs not installed".
    let err = classify_kube(
        "patch",
        "SnapshotPolicy",
        "snapshotpolicies",
        Some("media"),
        Some("nightly"),
        kube::Error::Api(
            kube::core::Status::failure(
                "snapshotpolicies.kopiur.home-operations.com \"nightly\" not found",
                "NotFound",
            )
            .with_code(404)
            .boxed(),
        ),
    );
    let msg = err.to_string();
    assert!(
        msg.contains("SnapshotPolicy \"nightly\" not found in namespace media"),
        "{msg}"
    );
    assert!(!msg.contains("does not know"), "{msg}");
}

#[test]
fn unknown_type_404_wins_even_for_object_calls() {
    // A get/patch against an uninstalled CRD also 404s — with the
    // NotFoundHandler message — and must report the missing CRDs.
    let err = classify_kube(
        "get",
        "SnapshotPolicy",
        "snapshotpolicies",
        Some("media"),
        Some("nightly"),
        kube::Error::Api(
            kube::core::Status::failure(
                "the server could not find the requested resource",
                "NotFound",
            )
            .with_code(404)
            .boxed(),
        ),
    );
    assert!(
        err.to_string()
            .contains("does not know the SnapshotPolicy resource type")
    );
}

#[test]
fn admission_denial_beats_the_403_rbac_arm_and_quotes_the_webhook() {
    // A denial often arrives as 403; it must NOT be misread as missing RBAC,
    // and the message must carry the webhook's own (actionable) text.
    let err = classify_kube(
        "create",
        "Snapshot",
        "snapshots",
        Some("media"),
        Some("s"),
        kube::Error::Api(
            kube::core::Status::failure(
                "admission webhook \"vkopiur.kopiur.home-operations.com\" denied the request: deletionPolicy Retain is forced for discovered snapshots",
                "Forbidden",
            )
            .with_code(403)
            .boxed(),
        ),
    );
    let msg = err.to_string();
    assert!(
        msg.contains("an admission webhook rejected this object"),
        "{msg}"
    );
    assert!(msg.contains("deletionPolicy Retain is forced"), "{msg}");
    assert!(!msg.contains("RBAC"), "{msg}");
}

#[test]
fn generic_api_error_points_at_cluster_health() {
    let err = classify_kube(
        "list",
        "Snapshot",
        "snapshots",
        Some("x"),
        None,
        api_err(500),
    );
    let msg = err.to_string();
    assert!(
        msg.contains("cannot list snapshots in namespace x"),
        "{msg}"
    );
    assert!(msg.contains("kubectl version"), "{msg}");
}

/// Every variant that wraps a kube error quotes the API server's own words
/// once, and never the `Status { .. }` struct kube's `Display` dumps. The
/// console shows this text as it is.
#[test]
fn wrapped_kube_errors_quote_the_apiserver_without_the_status_dump() {
    use std::error::Error as _;

    let api = |code: u16, reason: &str, message: &str| {
        kube::Error::Api(
            kube::core::Status::failure(message, reason)
                .with_code(code)
                .boxed(),
        )
    };
    let forbidden = r#"snapshots.kopiur.home-operations.com is forbidden: User "ana" cannot list"#;
    let missing = "the server could not find the requested resource";
    let cases = [
        (403, "Forbidden", forbidden),
        (404, "NotFound", missing),
        (500, "InternalError", "etcd timeout"),
    ];
    for (code, reason, message) in cases {
        let err = classify_kube(
            "list",
            "Snapshot",
            "snapshots",
            Some("media"),
            None,
            api(code, reason, message),
        );
        let text = err.to_string();
        assert!(
            text.contains(&format!("{code} {reason}: {message}")),
            "{text}"
        );
        for dump in ["Status {", "ApiError"] {
            assert!(!text.contains(dump), "{text}");
        }
        assert!(
            err.source()
                .is_some_and(|s| s.to_string().contains(message)),
            "the source chain still carries the whole kube error"
        );
    }
}
