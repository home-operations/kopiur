//! Which identities a replication selects: the component glob, the
//! structured matcher, include/exclude, and incomplete checkpoints (#477).

use super::*;

// --- component_glob_matches --------------------------------------------------
// The matcher is the api crate's exported one (the full behavior matrix lives
// in `kopiur_api::snapshot_replication`'s tests, next to the webhook's
// glob-syntax validation). This pins the mover-visible contract of the shared
// fn — the CRD semantics: anchored, per-component, `*` any run of characters
// (matching is per structured identity component, so there is no separator to
// "cross" — a `*` in a sourcePath pattern DOES span `/`).

#[test]
fn component_glob_is_the_shared_api_matcher() {
    assert!(component_glob_matches("mydb", "mydb"));
    assert!(!component_glob_matches("mydb", "mydb2"));
    assert!(component_glob_matches("/pvc/*", "/pvc/mydb"));
    // CRD-documented semantics: `*` matches any run INCLUDING `/` (this forked
    // from admission when the mover carried its own `/`-splitting matcher).
    assert!(component_glob_matches("/pvc/*", "/pvc/mydb/data"));
}

// --- matcher_matches ---------------------------------------------------------

#[test]
fn matcher_requires_every_present_field_and_absent_is_wildcard() {
    let triple = t("mydb", "prod", "/pvc/mydb");
    // hostname-only matcher: username/path are wildcards.
    assert!(matcher_matches(&matcher(None, Some("prod"), None), &triple));
    // Every present field must match.
    assert!(!matcher_matches(
        &matcher(Some("other"), Some("prod"), None),
        &triple
    ));
    assert!(matcher_matches(
        &matcher(Some("my*"), Some("pro?"), Some("/pvc/*")),
        &triple
    ));
}

#[test]
fn all_absent_matcher_matches_nothing() {
    // Webhook-refused upstream; the defensive reading is match-NOTHING so an
    // invalid matcher can never select — or exclude — everything.
    assert!(!matcher_matches(
        &matcher(None, None, None),
        &t("u", "h", "/p")
    ));
}

#[test]
fn matching_is_on_the_structured_triple_not_a_rendered_string() {
    // A username that CONTAINS '@' must be matched as one component — a
    // rendered-string matcher would split it wrong.
    let odd = t("a@b", "c", "/p");
    assert!(matcher_matches(&matcher(Some("a@b"), None, None), &odd));
    assert!(!matcher_matches(&matcher(Some("a"), None, None), &odd));
    assert!(!matcher_matches(&matcher(None, Some("b"), None), &odd));
}

// --- select_identities -------------------------------------------------------

#[test]
fn empty_include_selects_every_identity() {
    let selected = select_identities(&[], &[], &three_entries());
    assert_eq!(selected.len(), 3);
}

#[test]
fn include_narrows_and_exclude_wins() {
    let entries = three_entries();
    // Include everything on prod...
    let selected = select_identities(&[matcher(None, Some("prod"), None)], &[], &entries);
    assert_eq!(
        selected,
        BTreeSet::from([
            t("mydb", "prod", "/pvc/mydb"),
            t("otherdb", "prod", "/pvc/otherdb")
        ])
    );
    // ...but an exclude beats an include that also matches.
    let selected = select_identities(
        &[matcher(None, Some("prod"), None)],
        &[matcher(Some("other*"), None, None)],
        &entries,
    );
    assert_eq!(selected, BTreeSet::from([t("mydb", "prod", "/pvc/mydb")]));
}

#[test]
fn exclude_alone_subtracts_from_the_implicit_all() {
    let selected = select_identities(
        &[],
        &[matcher(None, Some("staging"), None)],
        &three_entries(),
    );
    assert_eq!(selected.len(), 2);
    assert!(!selected.contains(&t("mydb", "staging", "/pvc/mydb")));
}

// --- #477: incomplete checkpoints ---------------------------------------------

/// `entry` marked with kopia's `IncompleteReason`, as `snapshot list --json`
/// emits an interrupted upload's checkpoint even without `--incomplete`.
fn checkpoint(id: &str, user: &str, host: &str, path: &str, start: &str) -> SnapshotListEntry {
    kopiur_kopia::testutil::entry(id)
        .source(user, host, path)
        .at(start)
        .size(4096)
        .files(3)
        .incomplete("checkpoint")
        .build()
}

/// Issue #477 verbatim: a stray source checkpoint can never be migrated, so if
/// it counted as expected the post-verify failed forever ("1 of 1261 expected
/// snapshot(s) did not arrive"). It must be neither expected nor missing.
#[test]
fn source_checkpoint_is_never_expected_or_missing() {
    let mut source = three_entries();
    source.push(checkpoint(
        "ckpt",
        "mydb",
        "prod",
        "/pvc/mydb",
        "2026-09-17T18:55:54Z",
    ));
    let selected = select_identities(&[], &[], &source);
    let dest: Vec<_> = three_entries();
    assert!(missing_after_migrate(&source, &selected, &dest, false).is_empty());
    assert_eq!(expected_keys(&source, &selected, false).len(), 3);
    // latest_only must pick the newest COMPLETE snapshot, not the checkpoint.
    let latest = expected_keys(&source, &selected, true);
    assert!(!latest.contains(&(t("mydb", "prod", "/pvc/mydb"), ts("2026-09-17T18:55:54Z"))));
    assert!(
        !all_keys(&source).contains(&(t("mydb", "prod", "/pvc/mydb"), ts("2026-09-17T18:55:54Z")))
    );
}

/// An identity whose ONLY manifest is a checkpoint is not a replicable
/// identity, and a checkpoint an interrupted migrate left on the DESTINATION
/// never becomes a copy-CR correspondence.
#[test]
fn checkpoints_never_select_identities_or_correspond() {
    let ckpt_only = vec![checkpoint(
        "c",
        "u",
        "h",
        "/only-ckpt",
        "2026-09-17T18:00:00Z",
    )];
    assert!(select_identities(&[], &[], &ckpt_only).is_empty());

    let source = three_entries();
    let selected = select_identities(&[], &[], &source);
    let mut dest_ckpt = entry(
        "d-ckpt",
        "mydb",
        "prod",
        "/pvc/mydb",
        "2026-08-01T02:00:00Z",
        "2026-08-01T02:05:00Z",
    );
    dest_ckpt.incomplete = Some("checkpoint".into());
    assert!(correspondence_set(&source, &selected, &[dest_ckpt]).is_empty());
}

#[test]
fn incomplete_skipped_reports_only_matched_identities() {
    let mut source = three_entries();
    source.push(checkpoint(
        "c1",
        "mydb",
        "prod",
        "/pvc/mydb",
        "2026-09-17T18:55:54Z",
    ));
    source.push(checkpoint(
        "c2",
        "nobody",
        "else",
        "/x",
        "2026-09-17T18:55:54Z",
    ));
    let include = [matcher(Some("mydb"), None, None)];
    let skipped = incomplete_skipped(&include, &[], &source);
    assert_eq!(
        skipped.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
        ["c1"]
    );
    // exclude wins, exactly as for selection.
    let excluded = incomplete_skipped(&include, &[matcher(None, Some("prod"), None)], &source);
    assert!(excluded.is_empty());
}

/// Review finding on #477: an identity whose ONLY manifest is a checkpoint (an
/// interrupted FIRST backup) is never selected, since there is nothing to copy.
/// It must still be reported, or a checkpoint-only source replicates "nothing"
/// in total silence, the exact case an operator most needs to hear about.
#[test]
fn a_checkpoint_only_identity_is_still_reported() {
    let source = vec![checkpoint(
        "only",
        "u",
        "h",
        "/first-backup",
        "2026-09-17T18:00:00Z",
    )];
    assert!(select_identities(&[], &[], &source).is_empty());
    let skipped = incomplete_skipped(&[], &[], &source);
    assert_eq!(
        skipped.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
        ["only"]
    );
}
