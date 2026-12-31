//! What a bootstrap pass decides for a repository behind a kopia server.

use kopiur_api::repository::{ObservedRepositoryId, RepositoryRoute};
use serde_json::{Value, json};

use crate::health::{self, CreateGate};
use crate::repository::bootstrap::server::{
    FreshConnect, StorageSettings, next_unique_id, password_outdated,
};
use crate::repository::shared::RepoObject;
use crate::repository::tests::fixtures;
use crate::test_fixtures::{direct_repo, server_repo};

const PIN: &str = "kopia-server:https://kopia:51515";

pub(super) fn server_spec() -> Value {
    json!({ "encryption": null, "backend": { "kopiaServer": {
        "url": "https://kopia:51515",
        "login": { "username": "kopiur", "hostname": "cluster-a",
                   "passwordSecretRef": { "name": "login", "key": "password" } } } } })
}

fn id(raw: &str) -> Option<ObservedRepositoryId> {
    ObservedRepositoryId::parse(raw)
}

fn server_route() -> RepositoryRoute {
    server_repo("PerPolicy").route().unwrap()
}

/// Whatever the spec, the pin and the acknowledgement say, and whatever a connect fails
/// with: no create.
#[test]
fn nothing_ever_creates_through_a_server() {
    for spec_enabled in [true, false] {
        for pin in [None, Some(PIN)] {
            for ack in [None, Some(PIN)] {
                for reinit in [true, false] {
                    let gate = health::create_gate_for(&server_route(), spec_enabled, pin, ack);
                    assert_eq!(gate, CreateGate::Unsupported);
                    let effective = health::effective_create(gate, reinit);
                    assert!(!effective.allowed && !effective.via_reinit_ack);
                    assert_eq!(effective.block, None);
                    assert_eq!(super::super::valid_reinit_ack(gate, pin), None);
                    // Direct storage decides as before.
                    let direct = direct_repo().route().unwrap();
                    assert_eq!(
                        health::create_gate_for(&direct, spec_enabled, pin, ack),
                        health::create_gate(spec_enabled, pin, ack)
                    );
                }
            }
        }
    }
}

#[test]
fn a_changed_password_or_an_acknowledged_url_needs_a_connect() {
    let server = server_route();
    let direct = direct_repo().route().unwrap();
    let decide =
        |route, pin: &str, had, live| FreshConnect::decide(route, id(pin).as_ref(), had, live);
    for (pin, had, live, want) in [
        (PIN, Some("1"), Some("1"), FreshConnect::NotNeeded),
        (PIN, Some("1"), Some("2"), FreshConnect::PasswordChanged),
        // Never recorded, or not there now: nothing to compare.
        (PIN, None, Some("2"), FreshConnect::NotNeeded),
        (PIN, Some("1"), None, FreshConnect::NotNeeded),
        ("", None, Some("2"), FreshConnect::NotNeeded),
        (
            "kopia-server:https://old:51515",
            Some("1"),
            Some("1"),
            FreshConnect::UrlAcknowledged,
        ),
        // Matches no URL, not even as text.
        (
            "kopia-server:",
            Some("1"),
            Some("1"),
            FreshConnect::UrlAcknowledged,
        ),
    ] {
        assert_eq!(
            decide(&server, pin, had, live),
            want,
            "{pin} {had:?} {live:?}"
        );
        assert_eq!(want.needed(), want != FreshConnect::NotNeeded);
    }
    assert_eq!(
        decide(&direct, "9f3a", Some("1"), Some("2")),
        FreshConnect::NotNeeded
    );

    assert!(password_outdated(&server, Some("1"), Some("2")));
    assert!(!password_outdated(&server, Some("2"), Some("2")));
    assert!(!password_outdated(&server, None, Some("2")));
    assert!(!password_outdated(&direct, Some("1"), Some("2")));
}

/// `maintenance`, whose absence means "on", and every other setting for storage.
#[test]
fn a_server_is_asked_for_nothing_that_needs_the_storage() {
    let mut spec = server_spec();
    // Refused by validation, so this is the belt to it.
    spec["create"] = json!({ "enabled": true });
    spec["parameters"] = json!({ "epoch": { "minDuration": "6h" } });
    spec["moverDefaults"] = json!({ "throttle": { "uploadBytesPerSecond": 1 } });
    let repo = fixtures::namespaced(spec.clone(), json!({}));
    let settings = StorageSettings::of(&repo, &server_route());
    assert!(!settings.maintenance);
    assert!(settings.create.is_none() && settings.parameters.is_none());
    assert!(settings.mover_defaults.is_none());

    spec["backend"] = json!({ "s3": { "bucket": "b" } });
    spec["encryption"] = json!({ "passwordSecretRef": { "name": "pw" } });
    let repo = fixtures::namespaced(spec, json!({}));
    let settings = StorageSettings::of(&repo, &repo.any().route().unwrap());
    assert!(settings.maintenance);
    assert!(settings.create.is_some() && settings.parameters.is_some());
    assert!(settings.mover_defaults.is_some());
}

/// `status.uniqueId` moves to another URL only once that URL was acknowledged, and never
/// on a health probe.
#[test]
fn the_pin_follows_the_acknowledged_url_only() {
    let key = kopiur_api::consts::ALLOW_SERVER_URL_CHANGE_ANNOTATION;
    let old = "kopia-server:https://old:51515";
    let next = |pin: &str, ack: Option<&str>, observed: &str, probe: bool| {
        let mut repo = fixtures::namespaced(server_spec(), json!({ "uniqueId": pin }));
        repo.metadata.annotations = ack.map(|ack| [(key.to_string(), ack.to_string())].into());
        next_unique_id(repo.any(), &server_route(), Some(observed), probe)
    };
    let acked = Some("https://kopia:51515");
    for (pin, ack, observed, probe, want) in [
        ("", None, PIN, false, PIN),
        (PIN, None, PIN, false, PIN),
        (old, None, PIN, false, old),
        (old, Some("https://elsewhere:1"), PIN, false, old),
        (old, acked, PIN, false, PIN),
        (old, acked, PIN, true, old),
        ("kopia-server:", None, PIN, false, "kopia-server:"),
        ("kopia-server:", acked, PIN, false, PIN),
        // A result for another URL than the spec's, whoever acknowledged what.
        (old, acked, "kopia-server:https://third:1", false, old),
    ] {
        assert_eq!(
            next(pin, ack, observed, probe).as_deref(),
            Some(want),
            "{pin:?} {ack:?} {observed} probe={probe}"
        );
    }
}
