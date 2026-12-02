//! SarKey canonicalization: what forks a cache key and what does not.

use super::*;

// --- SarKey canonicalization --------------------------------------------

/// Group ORDER is an accident of how the proxy joined the header. Two
/// spellings of the same subject must be one cache entry, or the cache
/// silently halves its hit rate and doubles the SAR load.
#[test]
fn group_order_does_not_fork_the_key() {
    let a = SarKey::new(
        &identity("ada", &["platform", "sre"]),
        "list",
        "snapshots",
        None,
        None,
    );
    let b = SarKey::new(
        &identity("ada", &["sre", "platform"]),
        "list",
        "snapshots",
        None,
        None,
    );
    assert_eq!(a, b, "group order must not produce two different keys");
    assert_eq!(a.groups, vec!["platform".to_owned(), "sre".to_owned()]);
}

/// A duplicated group is the same membership. Deduping keeps `platform` and
/// `platform,platform` on one entry.
#[test]
fn duplicate_groups_collapse() {
    let key = SarKey::new(
        &identity("ada", &["platform", "platform"]),
        "list",
        "snapshots",
        None,
        None,
    );
    assert_eq!(key.groups, vec!["platform".to_owned()]);
}

/// The security-critical direction: different subjects must never collide.
/// If they did, one caller would inherit another's authorization.
#[test]
fn different_subjects_and_questions_are_different_keys() {
    let base = SarKey::new(&identity("ada", &["sre"]), "list", "snapshots", None, None);

    assert_ne!(
        base,
        SarKey::new(&identity("bob", &["sre"]), "list", "snapshots", None, None),
        "a different user must not share a decision",
    );
    assert_ne!(
        base,
        SarKey::new(
            &identity("ada", &["sre", "admins"]),
            "list",
            "snapshots",
            None,
            None
        ),
        "an extra group must not share a decision",
    );
    assert_ne!(
        base,
        SarKey::new(&identity("ada", &["sre"]), "get", "snapshots", None, None),
        "a different verb is a different question",
    );
    assert_ne!(
        base,
        SarKey::new(&identity("ada", &["sre"]), "list", "restores", None, None),
        "a different resource is a different question",
    );
    assert_ne!(
        base,
        SarKey::new(
            &identity("ada", &["sre"]),
            "list",
            "snapshots",
            Some("prod"),
            None
        ),
        "cluster-wide and namespaced are different questions",
    );
    assert_ne!(
        base,
        SarKey::new(
            &identity("ada", &["sre"]),
            "list",
            "snapshots",
            None,
            Some("nightly")
        ),
        "a named object is a different question from the collection",
    );
}

/// `extra` is impersonated and an authorizer may key on it, so it belongs in
/// the key. Without it, two callers whose only difference is a `userextras`
/// value would share one decision.
#[test]
fn userextras_are_part_of_the_key() {
    let mut with_extra = identity("ada", &["sre"]);
    with_extra
        .extra
        .insert("scopes".to_owned(), vec!["read".to_owned()]);

    assert_ne!(
        SarKey::new(&identity("ada", &["sre"]), "list", "snapshots", None, None),
        SarKey::new(&with_extra, "list", "snapshots", None, None),
        "a differing userextras value must not share a decision",
    );
}
