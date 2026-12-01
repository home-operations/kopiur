use super::*;

#[test]
fn fold_folds_both_concurrent_stamps() {
    // Read side of the clobber race test: two per-repo movers stamped
    // concurrently (map-key merge, proven non-clobbering on the write side
    // in kopiur-mover); the fold must surface BOTH.
    let repos = [
        rref("Repository", Some("ns"), "nas"),
        rref("ClusterRepository", None, "offsite"),
    ];
    let stamps: BTreeMap<String, String> = [
        (
            "Repository/ns/nas".to_string(),
            "2026-08-02T00:00:00+00:00".to_string(),
        ),
        (
            "ClusterRepository/offsite".to_string(),
            "2026-08-01T00:00:00+00:00".to_string(),
        ),
    ]
    .into();
    let folded = fold_verification(&keyed(&repos), &[], &stamps, &[], "ns");
    assert_eq!(folded.entries.len(), 2);
    assert_eq!(
        folded.entries[0].last_verified.as_deref(),
        Some("2026-08-02T00:00:00+00:00")
    );
    assert_eq!(
        folded.entries[1].last_verified.as_deref(),
        Some("2026-08-01T00:00:00+00:00")
    );
    // Flat = MIN across current repos ("everything verified as of T").
    assert_eq!(folded.flat.as_deref(), Some("2026-08-01T00:00:00+00:00"));
}

#[test]
fn fold_is_monotonic_and_flat_absent_until_every_repo_verified() {
    let repos = [
        rref("Repository", Some("ns"), "nas"),
        rref("ClusterRepository", None, "offsite"),
    ];
    // Only repo A has ever verified → flat must stay absent (a
    // partially-verified fleet must not display a reassuring timestamp).
    let existing = vec![kopiur_api::snapshot_policy::RepoVerification {
        repository: repos[0].clone(),
        last_verified: Some("2026-08-02T00:00:00+00:00".into()),
    }];
    let folded = fold_verification(&keyed(&repos), &existing, &BTreeMap::new(), &[], "ns");
    assert_eq!(folded.entries.len(), 2);
    assert!(folded.entries[1].last_verified.is_none());
    assert!(folded.flat.is_none(), "flat requires EVERY current repo");

    // A stale stamp (older than the entry) never regresses the entry.
    let stale: BTreeMap<String, String> = [(
        "Repository/ns/nas".to_string(),
        "2026-07-01T00:00:00+00:00".to_string(),
    )]
    .into();
    let folded = fold_verification(&keyed(&repos), &existing, &stale, &[], "ns");
    assert_eq!(
        folded.entries[0].last_verified.as_deref(),
        Some("2026-08-02T00:00:00+00:00"),
        "per-repo timestamps are monotonic"
    );
}

#[test]
fn fold_prunes_entries_for_repos_no_longer_in_spec() {
    // Audit m10: a stale entry for a REMOVED repo would pin the flat MIN
    // forever. The fold keys everything off the CURRENT repo set.
    let current = [rref("Repository", Some("ns"), "nas")];
    let existing = vec![
        kopiur_api::snapshot_policy::RepoVerification {
            repository: rref("Repository", Some("ns"), "nas"),
            last_verified: Some("2026-08-02T00:00:00+00:00".into()),
        },
        kopiur_api::snapshot_policy::RepoVerification {
            repository: rref("ClusterRepository", None, "removed"),
            last_verified: Some("2020-01-01T00:00:00+00:00".into()),
        },
    ];
    // The removed repo also left a stamp behind — it must not resurrect.
    let stamps: BTreeMap<String, String> = [(
        "ClusterRepository/removed".to_string(),
        "2026-08-03T00:00:00+00:00".to_string(),
    )]
    .into();
    let folded = fold_verification(&keyed(&current), &existing, &stamps, &[], "ns");
    assert_eq!(folded.entries.len(), 1);
    assert_eq!(folded.entries[0].repository.name, "nas");
    assert_eq!(
        folded.flat.as_deref(),
        Some("2026-08-02T00:00:00+00:00"),
        "the removed repo's ancient timestamp must not pin the MIN"
    );
}

#[test]
fn fold_takes_the_min_over_members_so_a_partial_repo_is_never_fully_verified() {
    let repos = [rref("Repository", Some("ns"), "a")];
    let members = vec!["m1".to_string(), "m2".to_string()];
    let mut stamps = BTreeMap::new();
    stamps.insert(
        "Repository/ns/a#m1".to_string(),
        "2026-08-02T00:00:00+00:00".to_string(),
    );
    // Only ONE of two members has verified.
    let folded = fold_verification(&keyed(&repos), &[], &stamps, &members, "ns");
    assert_eq!(
        folded.entries[0].last_verified, None,
        "a repository whose members are only PARTLY verified must not look verified"
    );
    assert_eq!(folded.flat, None);
    // Both members: the entry (and the flat field) is the MIN, i.e. the age
    // of the STALEST member — "everything is verified as of T".
    stamps.insert(
        "Repository/ns/a#m2".to_string(),
        "2026-08-05T00:00:00+00:00".to_string(),
    );
    let folded = fold_verification(&keyed(&repos), &[], &stamps, &members, "ns");
    assert_eq!(
        folded.entries[0].last_verified.as_deref(),
        Some("2026-08-02T00:00:00+00:00")
    );
    assert_eq!(folded.flat.as_deref(), Some("2026-08-02T00:00:00+00:00"));
}

#[test]
fn fold_flat_is_the_min_over_every_repo_times_member_cell() {
    let repos = [
        rref("Repository", Some("ns"), "a"),
        rref("ClusterRepository", None, "b"),
    ];
    let members = vec!["m1".to_string(), "m2".to_string()];
    let stamps: BTreeMap<String, String> = [
        ("Repository/ns/a#m1", "2026-08-09T00:00:00+00:00"),
        ("Repository/ns/a#m2", "2026-08-08T00:00:00+00:00"),
        ("ClusterRepository/b#m1", "2026-08-03T00:00:00+00:00"),
        ("ClusterRepository/b#m2", "2026-08-07T00:00:00+00:00"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let folded = fold_verification(&keyed(&repos), &[], &stamps, &members, "ns");
    assert_eq!(
        folded.entries[0].last_verified.as_deref(),
        Some("2026-08-08T00:00:00+00:00")
    );
    assert_eq!(
        folded.entries[1].last_verified.as_deref(),
        Some("2026-08-03T00:00:00+00:00")
    );
    assert_eq!(
        folded.flat.as_deref(),
        Some("2026-08-03T00:00:00+00:00"),
        "the flat field is the MIN over all (repo x member) cells"
    );
}
