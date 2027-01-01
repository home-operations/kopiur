use super::*;

#[test]
fn catalog_refresh_interval_schema_default_matches_the_duration_constant() {
    // The schema default is the STRING "1h"; the controller resolves an
    // absent value to the Duration constant. Keep them in lockstep so
    // server-side defaulting materializes exactly the resolver's fallback.
    let s = default_catalog_refresh_interval().expect("some");
    assert_eq!(
        crate::duration::parse_go_duration(&s),
        Some(crate::consts::DEFAULT_CATALOG_REFRESH_INTERVAL),
        "default_catalog_refresh_interval() string must parse to DEFAULT_CATALOG_REFRESH_INTERVAL"
    );
    // And the resolver agrees when the field is absent.
    assert_eq!(
        CatalogBounds::effective_refresh_interval(None),
        crate::consts::DEFAULT_CATALOG_REFRESH_INTERVAL
    );
}

#[test]
fn foreign_snapshots_serializes_to_bare_pascal_case_strings() {
    // Same wire encoding as TakeoverPolicy/NamespaceDeletePolicy — bare
    // PascalCase unit-variant strings, not a `{ "ignore": {} }` externally
    // tagged shape (this is a closed enum with no payload).
    assert_eq!(
        serde_json::to_value(ForeignSnapshots::Ignore).unwrap(),
        "Ignore"
    );
    assert_eq!(
        serde_json::to_value(ForeignSnapshots::Fallback).unwrap(),
        "Fallback"
    );
    assert_eq!(ForeignSnapshots::default(), ForeignSnapshots::Ignore);
    assert_eq!(
        serde_json::from_value::<ForeignSnapshots>(serde_json::json!("Ignore")).unwrap(),
        ForeignSnapshots::Ignore
    );
    assert_eq!(
        serde_json::from_value::<ForeignSnapshots>(serde_json::json!("Fallback")).unwrap(),
        ForeignSnapshots::Fallback
    );
    // Unknown variant rejected.
    assert!(serde_json::from_value::<ForeignSnapshots>(serde_json::json!("Delete")).is_err());
}

#[test]
fn snapshot_adoption_serializes_to_bare_pascal_case_strings() {
    // Same wire encoding as ForeignSnapshots/NamespaceDeletePolicy — bare
    // PascalCase unit-variant strings.
    assert_eq!(
        serde_json::to_value(SnapshotAdoption::Adopt).unwrap(),
        "Adopt"
    );
    assert_eq!(
        serde_json::to_value(SnapshotAdoption::Ignore).unwrap(),
        "Ignore"
    );
    assert_eq!(SnapshotAdoption::default(), SnapshotAdoption::Adopt);
    assert_eq!(
        serde_json::from_value::<SnapshotAdoption>(serde_json::json!("Adopt")).unwrap(),
        SnapshotAdoption::Adopt
    );
    assert_eq!(
        serde_json::from_value::<SnapshotAdoption>(serde_json::json!("Ignore")).unwrap(),
        SnapshotAdoption::Ignore
    );
    // Unknown variant rejected.
    assert!(serde_json::from_value::<SnapshotAdoption>(serde_json::json!("Fallback")).is_err());
}

#[test]
fn effective_adoption_precedence_matrix() {
    let repo_adopt = CatalogBounds {
        adoption: Some(SnapshotAdoption::Adopt),
        ..Default::default()
    };
    let repo_ignore = CatalogBounds {
        adoption: Some(SnapshotAdoption::Ignore),
        ..Default::default()
    };
    let repo_unset = CatalogBounds::default();
    let adoption =
        |policy, repo: Option<&CatalogBounds>| effective_adoption(policy, repo, OtherWriters::None);

    // Policy wins over repo, either direction.
    assert_eq!(
        adoption(Some(SnapshotAdoption::Ignore), Some(&repo_adopt)),
        SnapshotAdoption::Ignore
    );
    assert_eq!(
        adoption(Some(SnapshotAdoption::Adopt), Some(&repo_ignore)),
        SnapshotAdoption::Adopt
    );
    // Policy absent ⇒ repo value.
    assert_eq!(adoption(None, Some(&repo_ignore)), SnapshotAdoption::Ignore);
    assert_eq!(adoption(None, Some(&repo_adopt)), SnapshotAdoption::Adopt);
    // Both absent (or repo catalog present but field unset) ⇒ Adopt.
    assert_eq!(adoption(None, None), SnapshotAdoption::Adopt);
    assert_eq!(adoption(None, Some(&repo_unset)), SnapshotAdoption::Adopt);
}

#[test]
fn where_others_may_write_only_an_explicit_setting_adopts() {
    let bounds = |adoption| CatalogBounds {
        adoption,
        ..Default::default()
    };
    let shared = |policy, repo: Option<&CatalogBounds>| {
        effective_adoption(policy, repo, OtherWriters::Possible)
    };
    assert_eq!(shared(None, None), SnapshotAdoption::Ignore);
    assert_eq!(shared(None, Some(&bounds(None))), SnapshotAdoption::Ignore);
    let adopt = bounds(Some(SnapshotAdoption::Adopt));
    assert_eq!(shared(None, Some(&adopt)), SnapshotAdoption::Adopt);
    assert_eq!(
        shared(Some(SnapshotAdoption::Adopt), None),
        SnapshotAdoption::Adopt
    );
    assert_eq!(
        shared(Some(SnapshotAdoption::Ignore), Some(&adopt)),
        SnapshotAdoption::Ignore
    );
}

#[test]
fn effective_foreign_snapshots_defaults_to_ignore() {
    // Absent catalog.
    assert_eq!(
        CatalogBounds::effective_foreign_snapshots(None),
        ForeignSnapshots::Ignore
    );
    // Catalog present but the field unset.
    let bare = CatalogBounds::default();
    assert_eq!(
        CatalogBounds::effective_foreign_snapshots(Some(&bare)),
        ForeignSnapshots::Ignore
    );
    // Explicit value resolves verbatim.
    let explicit = CatalogBounds {
        foreign_snapshots: Some(ForeignSnapshots::Fallback),
        ..Default::default()
    };
    assert_eq!(
        CatalogBounds::effective_foreign_snapshots(Some(&explicit)),
        ForeignSnapshots::Fallback
    );
}
