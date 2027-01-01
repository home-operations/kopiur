//! When a kopia server's URL may change: on an edit, and on an object already stored.

use std::collections::BTreeMap;

use super::*;
use crate::ClusterRepository;
use crate::backend::Backend;
use crate::consts::ALLOW_SERVER_URL_CHANGE_ANNOTATION;
use crate::error::ServerAccessError;
use crate::repository::{AnyRepository, Repository};
use crate::testutil::from_yaml;

use super::kopia_server::{SERVER, assert_well_formed};

#[test]
fn a_stored_url_that_is_not_the_pinned_one_waits_for_the_acknowledgement() {
    let acknowledged = |pin: &str, ack: Option<&str>| {
        let annotate = |meta: &mut kube::core::ObjectMeta| {
            let (Some(ack), key) = (ack, ALLOW_SERVER_URL_CHANGE_ANNOTATION) else {
                return;
            };
            meta.annotations = Some(BTreeMap::from([(key.to_string(), ack.to_string())]));
        };
        let mut repo = Repository::new("r", from_yaml(SERVER));
        annotate(&mut repo.metadata);
        repo.status.get_or_insert_default().unique_id = Some(pin.into());
        let mut cluster = ClusterRepository::new(
            "r",
            from_yaml(&format!("{SERVER}allowedNamespaces: {{ all: true }}\n")),
        );
        annotate(&mut cluster.metadata);
        cluster.status.get_or_insert_default().unique_id = Some(pin.into());
        let answers = [
            validate_repository_access(AnyRepository::from(&repo)),
            validate_repository_access(AnyRepository::from(&cluster)),
        ];
        assert_eq!(answers[0], answers[1], "{pin}");
        answers[0].clone()
    };
    let moved: ValidationError = ServerAccessError::UrlChangeNotAcknowledged {
        url: "https://kopia:51515".into(),
    }
    .into();
    let unreadable: ValidationError = ServerAccessError::PinUnreadable {
        pinned: "kopia-server:".into(),
        url: "https://kopia:51515".into(),
    }
    .into();
    assert_well_formed(&unreadable);
    for (pin, want) in [
        ("kopia-server:https://old:51515", moved),
        ("kopia-server:", unreadable),
    ] {
        for ack in [None, Some("true"), Some("https://old:51515")] {
            assert_eq!(acknowledged(pin, ack), vec![want.clone()], "{pin} {ack:?}");
        }
        for ack in ["https://kopia:51515", "https://KOPIA:51515/"] {
            assert_eq!(acknowledged(pin, Some(ack)), vec![], "{pin} {ack}");
        }
    }
    assert_eq!(acknowledged("kopia-server:https://kopia:51515", None), []);
}

#[test]
fn a_new_url_needs_an_acknowledgement_naming_it() {
    let at = |url: &str| -> Backend {
        from_yaml(&format!(
            "kopiaServer: {{ url: \"{url}\", login: {{ username: u, hostname: h, \
             passwordSecretRef: {{ name: l }} }} }}"
        ))
    };
    let (old, new) = (at("https://old:51515"), at("https://new:51515"));
    let pin = Some("kopia-server:https://old:51515");
    let ack = |value: &str| {
        BTreeMap::from([(
            ALLOW_SERVER_URL_CHANGE_ANNOTATION.to_string(),
            value.to_string(),
        )])
    };
    let refused: ValidationError = ServerAccessError::UrlChangeNotAcknowledged {
        url: "https://new:51515".into(),
    }
    .into();
    assert_well_formed(&refused);
    assert!(
        refused
            .to_string()
            .contains("kopiur.home-operations.com/allow-server-url-change: https://new:51515"),
        "{refused}"
    );

    for annotations in [
        None,
        Some(ack("true")),
        Some(ack("https://old:51515")),
        Some(ack("")),
    ] {
        assert_eq!(
            validate_server_url_change(&old, &new, pin, annotations.as_ref()),
            Err(refused.clone()),
            "{annotations:?}"
        );
    }
    // A pin nobody can read still means the repository was in use.
    for pin in ["kopia-server:", "9f3a"] {
        assert_eq!(
            validate_server_url_change(&old, &new, Some(pin), None),
            Err(refused.clone())
        );
    }
    for value in ["https://new:51515", "https://NEW:51515/"] {
        let ok = validate_server_url_change(&old, &new, pin, Some(&ack(value)));
        assert_eq!(ok, Ok(()), "{value}");
    }
}

#[test]
fn a_url_edit_that_changes_no_repository_needs_no_acknowledgement() {
    let at = |url: &str| -> Backend {
        from_yaml(&format!(
            "kopiaServer: {{ url: \"{url}\", login: {{ username: u, hostname: h, \
             passwordSecretRef: {{ name: l }} }} }}"
        ))
    };
    let pin = Some("kopia-server:https://a:443");
    let s3: Backend = from_yaml("s3: { bucket: b }");
    let other: Backend = from_yaml("s3: { bucket: c }");
    for (why, old, new, pin) in [
        (
            "another spelling",
            at("https://a"),
            at("https://A:443/"),
            pin,
        ),
        ("never connected", at("https://a"), at("https://b"), None),
        (
            "never connected",
            at("https://a"),
            at("https://b"),
            Some(""),
        ),
        (
            "back to the pinned URL",
            at("https://b"),
            at("https://a"),
            pin,
        ),
        (
            "the URL itself is untouched",
            at("https://b"),
            at("https://b"),
            pin,
        ),
        (
            "an unreadable URL, untouched",
            at("http://b"),
            at("http://b"),
            pin,
        ),
        (
            "refused by validate_backend",
            at("https://a"),
            at("http://b"),
            pin,
        ),
        ("not a server", s3, other, Some("9f3a")),
    ] {
        assert_eq!(
            validate_server_url_change(&old, &new, pin, None),
            Ok(()),
            "{why}"
        );
    }
}

/// The acknowledgement lets the repository connect. Everybody else waits until it has.
#[test]
fn a_new_url_is_for_the_repository_alone_until_it_has_connected() {
    let repo = |pinned: &str, backend: serde_json::Value| -> crate::Repository {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
            "metadata": { "name": "nas", "namespace": "media" },
            "spec": { "backend": backend }, "status": { "uniqueId": pinned } }))
        .unwrap()
    };
    let server = serde_json::json!({ "kopiaServer": { "url": "https://kopia:51515",
        "login": { "username": "u", "hostname": "h", "passwordSecretRef": { "name": "p" } } } });
    let s3 = serde_json::json!({ "s3": { "bucket": "b" } });
    for (pinned, backend, connected) in [
        ("kopia-server:https://old:51515", &server, false),
        ("kopia-server:", &server, false),
        ("kopia-server:https://kopia:51515", &server, true),
        // Never connected at all: its phase says so.
        ("", &server, true),
        ("9f3a", &s3, true),
    ] {
        let repo = repo(pinned, backend.clone());
        let result = crate::validate::validate_server_connected((&repo).into());
        assert_eq!(result.is_ok(), connected, "{pinned:?}");
        if let Err(e) = result {
            assert_eq!(crate::message_shape_issue(&e.to_string()), None, "{e}");
        }
    }
}
