use super::*;

#[test]
fn an_empty_pin_is_no_pin() {
    assert_eq!(ObservedRepositoryId::parse(""), None);
    assert_eq!(NonEmptyId::new(""), None);
}

#[test]
fn a_kopia_unique_id_is_direct() {
    let id = ObservedRepositoryId::parse("9f3a").unwrap();
    assert_eq!(
        id,
        ObservedRepositoryId::Direct(NonEmptyId::new("9f3a").unwrap())
    );
    assert_eq!(id.to_string(), "9f3a");
}

#[test]
fn a_server_pin_round_trips_through_status() {
    let url = ServerUrl::parse("https://kopia:51515").unwrap();
    let id = ObservedRepositoryId::Server(url);
    assert_eq!(id.to_string(), "kopia-server:https://kopia:51515");
    assert_eq!(ObservedRepositoryId::parse(&id.to_string()), Some(id));
}

/// Reading a damaged pin as "never initialized" would let a create run over an
/// existing repository, and reading it as a kopia ID would be a lie.
#[test]
fn a_damaged_server_pin_is_still_a_pin() {
    for raw in ["kopia-server:", "kopia-server:http://kopia"] {
        match ObservedRepositoryId::parse(raw).expect(raw) {
            ObservedRepositoryId::UnreadableServer(pin) => assert_eq!(pin.as_str(), raw),
            other @ (ObservedRepositoryId::Direct(_) | ObservedRepositoryId::Server(_)) => {
                panic!("{raw}: {other:?}")
            }
        }
    }
}

#[test]
fn a_direct_id_cannot_look_like_a_server_pin() {
    assert_eq!(NonEmptyId::new("kopia-server:https://kopia:1"), None);
    assert_eq!(NonEmptyId::new("kopia-server:"), None);
}

#[test]
fn every_pin_survives_status() {
    for raw in [
        "9f3a",
        " ",
        "kopia-server",
        "kopia-server:https://kopia:51515",
        "kopia-server:https://KOPIA/",
        "kopia-server:",
        "kopia-server:nonsense",
    ] {
        let id = ObservedRepositoryId::parse(raw).expect(raw);
        assert_eq!(
            ObservedRepositoryId::parse(&id.to_string()),
            Some(id),
            "{raw}"
        );
    }
}
