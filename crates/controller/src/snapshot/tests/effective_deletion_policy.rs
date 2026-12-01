use super::*;

// --- effective_deletion_policy ------------------------------------------

#[test]
fn discovered_is_forced_to_retain_regardless_of_spec() {
    for p in [
        None,
        Some(DeletionPolicy::Delete),
        Some(DeletionPolicy::Orphan),
        Some(DeletionPolicy::Retain),
    ] {
        assert_eq!(
            effective_deletion_policy(p, Some(Origin::Discovered)),
            DeletionPolicy::Retain
        );
    }
}

#[test]
fn produced_defaults_to_delete_when_unset() {
    assert_eq!(
        effective_deletion_policy(None, Some(Origin::Scheduled)),
        DeletionPolicy::Delete
    );
    assert_eq!(
        effective_deletion_policy(None, Some(Origin::Manual)),
        DeletionPolicy::Delete
    );
}

#[test]
fn produced_honors_explicit_spec_policy() {
    assert_eq!(
        effective_deletion_policy(Some(DeletionPolicy::Orphan), Some(Origin::Manual)),
        DeletionPolicy::Orphan
    );
    assert_eq!(
        effective_deletion_policy(Some(DeletionPolicy::Retain), Some(Origin::Scheduled)),
        DeletionPolicy::Retain
    );
}

#[test]
fn adopted_defaults_to_delete_like_produced_not_retain() {
    // M5: an adopted row is managed like any produced backup (Scheduled/Manual),
    // NOT forced to Retain like Discovered — retention is the whole point of
    // adoption, so the default must be Delete when the spec leaves it unset.
    assert_eq!(
        effective_deletion_policy(None, Some(Origin::Adopted)),
        DeletionPolicy::Delete
    );
    assert_eq!(
        effective_deletion_policy(Some(DeletionPolicy::Orphan), Some(Origin::Adopted)),
        DeletionPolicy::Orphan
    );
}

#[test]
fn replicated_defaults_to_delete_like_produced() {
    // A replication copy CR is minted WITH `deletionPolicy: Delete`; the
    // produced-row fallback matches that contract for hand-made rows too.
    assert_eq!(
        effective_deletion_policy(None, Some(Origin::Replicated)),
        DeletionPolicy::Delete
    );
    assert_eq!(
        effective_deletion_policy(Some(DeletionPolicy::Retain), Some(Origin::Replicated)),
        DeletionPolicy::Retain
    );
}

#[test]
fn unparseable_origin_is_forced_to_retain_regardless_of_spec() {
    // `None` = resolve_origin could not parse the origin marker: the finalizer
    // of a row this build cannot classify must never delete a manifest, while
    // Retain still releases the CR (never wedges deletion).
    for p in [
        None,
        Some(DeletionPolicy::Delete),
        Some(DeletionPolicy::Orphan),
        Some(DeletionPolicy::Retain),
    ] {
        assert_eq!(effective_deletion_policy(p, None), DeletionPolicy::Retain);
    }
}
