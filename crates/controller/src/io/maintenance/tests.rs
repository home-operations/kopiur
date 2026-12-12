use super::*;
use kopiur_api::common::RepositoryRef;
use kopiur_api::maintenance::{
    MaintenanceSpec, MaintenanceStatus, ObservedIndexBlobs, Ownership, default_maintenance_schedule,
};

/// A `Maintenance` referencing `(kind, name[, namespace])`, optionally
/// carrying a post-run index-blob recount.
fn maint(
    ns: &str,
    kind: RepositoryKind,
    repo_name: &str,
    repo_ns: Option<&str>,
    observed: Option<(i64, &str)>,
) -> Maintenance {
    let mut m = Maintenance::new(
        &format!("{repo_name}-maint"),
        MaintenanceSpec {
            repository: RepositoryRef {
                kind,
                name: repo_name.into(),
                namespace: repo_ns.map(str::to_string),
            },
            schedule: default_maintenance_schedule(),
            ownership: Ownership {
                owner: "lease".into(),
                owner_aliases: Vec::new(),
                takeover_policy: Default::default(),
            },
            mover: None,
            failure_policy: None,
            credential_projection: None,
            readiness: None,
        },
    );
    m.metadata.namespace = Some(ns.into());
    m.status = Some(MaintenanceStatus {
        observed_index_blobs: observed.map(|(count, observed_at)| ObservedIndexBlobs {
            count,
            observed_at: observed_at.into(),
        }),
        ..Default::default()
    });
    m
}

/// #458: the recount is read from whichever `Maintenance` covers the
/// repository — managed or hand-authored, since both run real maintenance
/// against the same repository — and an unrelated one must never leak in.
#[test]
fn newest_observed_index_blobs_reads_the_covering_maintenance() {
    let items = vec![
        maint(
            "prod",
            RepositoryKind::Repository,
            "nas",
            None,
            Some((312, "2026-06-02T09:30:00Z")),
        ),
        // A different repository in the same namespace: not ours.
        maint(
            "prod",
            RepositoryKind::Repository,
            "other",
            None,
            Some((9999, "2026-06-09T00:00:00Z")),
        ),
    ];
    assert_eq!(
        newest_observed_index_blobs(
            items.clone(),
            RepositoryKind::Repository,
            "nas",
            Some("prod")
        ),
        Some((312, "2026-06-02T09:30:00Z".to_string()))
    );
    // A repository nothing covers has no recount — NOT a zero count.
    assert_eq!(
        newest_observed_index_blobs(items, RepositoryKind::Repository, "absent", Some("prod")),
        None
    );
}

/// With several covering `Maintenance` CRs the newest recount wins, and a
/// covering CR that has never completed a run contributes nothing (rather
/// than a zero that would read as a perfectly healthy index).
#[test]
fn newest_observed_index_blobs_picks_the_newest_and_skips_unmeasured() {
    let items = vec![
        maint(
            "ops",
            RepositoryKind::ClusterRepository,
            "shared",
            None,
            Some((800, "2026-06-01T00:00:00Z")),
        ),
        maint(
            "other",
            RepositoryKind::ClusterRepository,
            "shared",
            None,
            Some((312, "2026-06-05T00:00:00Z")),
        ),
        maint(
            "third",
            RepositoryKind::ClusterRepository,
            "shared",
            None,
            None,
        ),
    ];
    assert_eq!(
        newest_observed_index_blobs(items, RepositoryKind::ClusterRepository, "shared", None),
        Some((312, "2026-06-05T00:00:00Z".to_string()))
    );

    let never_ran = vec![maint(
        "ops",
        RepositoryKind::ClusterRepository,
        "shared",
        None,
        None,
    )];
    assert_eq!(
        newest_observed_index_blobs(never_ran, RepositoryKind::ClusterRepository, "shared", None),
        None
    );
}

/// F3: the newest recount is chosen on the PARSED instant, so a mixed
/// offset spelling cannot promote a stale count.
///
/// `Z` (0x5a) sorts above `+` (0x2b) and `-` (0x2d), so a raw-string `max`
/// ranks `…T00:00:00Z` ABOVE the strictly later `…T00:00:00-01:00`. The
/// mover always writes the `+00:00` form, but a hand-authored `Maintenance`
/// — or a `kubectl patch` — writes `Z`, and then the STALE pre-compaction
/// count wins and `IndexBlobHealth` quotes the number #458 exists to stop
/// quoting.
#[test]
fn the_newest_recount_is_ranked_chronologically_not_lexicographically() {
    let items = vec![
        // STALE (00:00Z), hand-patched with a `Z` — which sorts ABOVE the
        // `-` of the fresher stamp at the very same character position.
        maint(
            "ops",
            RepositoryKind::ClusterRepository,
            "shared",
            None,
            Some((9_999, "2026-06-09T00:00:00Z")),
        ),
        // FRESH: 01:00Z, an hour LATER, yet its string sorts lower.
        maint(
            "other",
            RepositoryKind::ClusterRepository,
            "shared",
            None,
            Some((312, "2026-06-09T00:00:00-01:00")),
        ),
    ];
    assert_eq!(
        newest_observed_index_blobs(items, RepositoryKind::ClusterRepository, "shared", None),
        Some((312, "2026-06-09T00:00:00-01:00".to_string())),
        "the later instant must win regardless of how its offset is spelled"
    );
    // And a non-UTC offset is placed on the real timeline, not on its digits.
    let offsets = vec![
        maint(
            "ops",
            RepositoryKind::ClusterRepository,
            "shared",
            None,
            Some((9_999, "2026-06-09T02:00:00+00:00")),
        ),
        maint(
            "other",
            RepositoryKind::ClusterRepository,
            "shared",
            None,
            // 03:00Z — later, though "01" sorts below "02".
            Some((312, "2026-06-09T01:00:00-02:00")),
        ),
    ];
    assert_eq!(
        newest_observed_index_blobs(offsets, RepositoryKind::ClusterRepository, "shared", None),
        Some((312, "2026-06-09T01:00:00-02:00".to_string()))
    );
}

/// An [`ObservedIndexBlobs`] sub-object with no real content —
/// hand-authored, or server-side-defaulted by the apiserver — decodes to
/// `count: 0` with an empty stamp. It must be discarded, not ranked: a zero
/// count adopted onto a repository with no count of its own would publish
/// "0 index blobs", reading as a perfectly healthy index and clearing a real
/// warning. Same for any stamp we cannot place in time.
#[test]
fn an_unparseable_observation_stamp_is_not_an_observation() {
    for stamp in ["", "soon", "2026-06-02"] {
        let items = vec![maint(
            "prod",
            RepositoryKind::Repository,
            "nas",
            None,
            Some((0, stamp)),
        )];
        assert_eq!(
            newest_observed_index_blobs(items, RepositoryKind::Repository, "nas", Some("prod")),
            None,
            "a {stamp:?} stamp must not be ranked as an observation"
        );
    }
    // ...while a real observation beside it still wins.
    let items = vec![
        maint(
            "prod",
            RepositoryKind::Repository,
            "nas",
            None,
            Some((0, "")),
        ),
        maint(
            "other",
            RepositoryKind::Repository,
            "nas",
            Some("prod"),
            Some((312, "2026-06-02T09:30:00Z")),
        ),
    ];
    assert_eq!(
        newest_observed_index_blobs(items, RepositoryKind::Repository, "nas", Some("prod")),
        Some((312, "2026-06-02T09:30:00Z".to_string()))
    );
}

/// The namespaced-install scope caveat, as a test: a `ClusterRepository`
/// whose `Maintenance` was placed in a namespace the informer does not
/// watch is simply NOT in the store, and "not in the store" must be `None`
/// — leave the bootstrap count standing — never a zero.
#[test]
fn a_maintenance_outside_the_watched_scope_is_simply_absent() {
    // What a namespace-scoped informer holds: everything except the
    // foreign-namespace Maintenance that actually covers `shared`.
    let visible = vec![maint(
        "watched",
        RepositoryKind::Repository,
        "unrelated",
        None,
        Some((7, "2026-06-05T00:00:00Z")),
    )];
    assert_eq!(
        newest_observed_index_blobs(visible, RepositoryKind::ClusterRepository, "shared", None),
        None,
        "an out-of-scope Maintenance must read as no observation at all"
    );
}

/// Field ownership for the post-run measurements on `Maintenance.status`
/// (#458): the **mover** writes `quick`/`full.last_content_reclaimed_bytes`
/// and `observed_index_blobs`; the controller only ever READS them (typed,
/// through `MaintenanceStatus`, which is why their camelCase wire spellings
/// have no business appearing in controller source at all).
///
/// This matters because `Maintenance.status` has two writers and a merge
/// patch on `conditions` replaces the whole array — a controller-side write
/// that also named these keys could clobber a figure the mover measured
/// seconds earlier, resurrecting exactly the "this number is a lie" report
/// #458 was filed for. A source scan is crude but catches the mistake at the
/// moment someone makes it; the keys are distinctive enough that a false
/// positive is not plausible.
///
/// The needles are assembled at runtime so this test's own source does not
/// contain them.
#[test]
fn controller_never_writes_the_movers_maintenance_measurements() {
    let needles = [
        concat!("lastContentReclaimed", "Bytes"),
        concat!("observedIndex", "Blobs"),
    ];
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut offenders = Vec::new();
    let mut files = vec![src];
    while let Some(path) = files.pop() {
        if path.is_dir() {
            for entry in std::fs::read_dir(&path).expect("read controller src") {
                files.push(entry.expect("dir entry").path());
            }
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let body = std::fs::read_to_string(&path).expect("read source file");
        for needle in needles {
            if body.contains(needle) {
                offenders.push(format!("{} names {needle}", path.display()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "the controller must not write the mover-owned Maintenance status keys: \
             {offenders:?}. If the hit is a doc comment, name the Rust field \
             (`observed_index_blobs`) or link the type instead of writing the camelCase \
             wire spelling — the scan is deliberately literal so that a real \
             `json!({{ \"...\": … }})` status write cannot hide from it."
    );
}
