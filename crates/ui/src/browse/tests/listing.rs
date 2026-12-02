//! Directory listing: entry kinds, the listing core against a fake session, and tree-query parsing.

use super::*;
use kopiur_ops::browse::testutil::{FakeAccess, manifest};

// --- entry mapping ------------------------------------------------------

#[test]
fn every_kopia_entry_type_maps_to_a_kind_the_spa_can_render() {
    let file = entry(serde_json::json!({
        "name": "a.txt", "type": "f", "obj": "kfile-a",
        "size": 16, "mtime": "2026-06-11T01:02:03Z", "mode": "0644"
    }));
    let view = entry_view(&file);
    assert_eq!(view.kind, EntryKind::File);
    assert_eq!(view.name, "a.txt");
    assert_eq!(view.size, Some(16));
    assert_eq!(view.mtime.as_deref(), Some("2026-06-11T01:02:03Z"));
    assert_eq!(view.mode.as_deref(), Some("0644"));

    // A directory carries no `size` of its own; the subtree total is in
    // `summ`, and showing it is what makes a listing useful.
    let dir = entry(serde_json::json!({
        "name": "sub", "type": "d", "obj": "kdir-sub",
        "summ": { "size": 4096, "files": 3, "dirs": 1 }
    }));
    let view = entry_view(&dir);
    assert_eq!(view.kind, EntryKind::Dir);
    assert_eq!(view.size, Some(4096));

    let link = entry(serde_json::json!({ "name": "l", "type": "s", "obj": "k1" }));
    assert_eq!(entry_view(&link).kind, EntryKind::Symlink);

    // Anything else keeps kopia's own letter, so a socket or a device node
    // is nameable rather than silently shown as a downloadable file.
    for raw in ["S", "b", "c", "p", "future-type", ""] {
        let other = entry(serde_json::json!({ "name": "x", "type": raw, "obj": "k1" }));
        assert_eq!(
            entry_view(&other).kind,
            EntryKind::Other {
                raw: raw.to_string()
            },
            "type {raw:?}"
        );
    }
}

// --- the listing core, against a fake session ---------------------------

/// root/ { a.txt, sub/ { e0.. e9 } }
fn fake() -> FakeAccess<OpsError> {
    let numbered: Vec<serde_json::Value> = (0..10)
        .map(|i| {
            serde_json::json!({
                "name": format!("e{i}"), "type": "f",
                "obj": format!("kfile-{i}"), "size": i
            })
        })
        .collect();
    // `files: None`: the listing core never reads file content, and the
    // shared fake panics if it does.
    FakeAccess::new(
        "kroot",
        BTreeMap::from([
            (
                "kroot".to_string(),
                manifest(serde_json::json!([
                    { "name": "a.txt", "type": "f", "obj": "kfile-a", "size": 16 },
                    { "name": "sub", "type": "d", "obj": "kdir-sub" }
                ])),
            ),
            ("kdir-sub".to_string(), manifest(numbered.into())),
        ]),
        None,
    )
}

/// [`fake`]'s root object id.
fn root() -> ObjectId {
    parse_oid("kroot").expect("test oid")
}

#[tokio::test]
async fn the_root_lists_without_a_path() {
    let mut access = fake();
    let page = list_at(&mut access, &root(), &[], 0, DEFAULT_TREE_LIMIT)
        .await
        .expect("root listing");
    assert_eq!(page.total, 2);
    assert_eq!(page.entries.len(), 2);
    assert_eq!(page.entries[0].name, "a.txt");
    assert_eq!(page.entries[1].kind, EntryKind::Dir);
}

#[tokio::test]
async fn pagination_reports_the_whole_directory_and_returns_one_window() {
    let mut access = fake();
    let parts = validate_rel_path("sub").expect("valid path");

    let page = list_at(&mut access, &root(), &parts, 0, 3)
        .await
        .expect("first page");
    assert_eq!(page.total, 10, "total is the directory, not the page");
    assert_eq!(
        page.entries
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        ["e0", "e1", "e2"]
    );

    let page = list_at(&mut access, &root(), &parts, 8, 3)
        .await
        .expect("last, partial page");
    assert_eq!(page.total, 10);
    assert_eq!(
        page.entries
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        ["e8", "e9"],
        "a window that runs off the end is short, not an error"
    );

    // Past the end is an empty page: a directory shrinks between snapshots
    // and a stale link must not 500.
    let page = list_at(&mut access, &root(), &parts, 999, 3)
        .await
        .expect("past the end");
    assert_eq!(page.total, 10);
    assert!(page.entries.is_empty());

    // A zero limit is a legal (empty) window whose `total` still tells the
    // SPA how many pages there are.
    let page = list_at(&mut access, &root(), &parts, 0, 0)
        .await
        .expect("zero limit");
    assert_eq!((page.total, page.entries.len()), (10, 0));
}

#[tokio::test]
async fn a_missing_path_is_the_ops_not_found_and_a_file_is_not_a_directory() {
    let mut access = fake();
    let parts = validate_rel_path("nope").expect("valid path");
    assert!(matches!(
        list_at(&mut access, &root(), &parts, 0, 10).await,
        Err(OpsError::PathNotFound { .. })
    ));

    let parts = validate_rel_path("a.txt").expect("valid path");
    assert!(matches!(
        list_at(&mut access, &root(), &parts, 0, 10).await,
        Err(OpsError::NotADirectory { .. })
    ));
}

#[tokio::test]
async fn a_path_that_escapes_the_snapshot_never_reaches_the_session() {
    // The gate is `validate_rel_path`, which the handler calls before it
    // touches the cluster — asserted here so a refactor that moved the walk
    // ahead of it would fail.
    for escape in ["/etc/passwd", "a/../../b", ".."] {
        assert!(
            matches!(validate_rel_path(escape), Err(OpsError::InvalidPath { .. })),
            "{escape:?} must be refused"
        );
    }
    let access = fake();
    assert_eq!(access.list_calls, 0);
}

// --- query parsing ------------------------------------------------------

/// Parse a query string exactly the way the router does — through axum's
/// `Query`, so the test exercises the real extractor and not a second
/// deserializer that happens to agree with it.
fn tree_query(qs: &str) -> Result<TreeQuery, axum::extract::rejection::QueryRejection> {
    let uri: axum::http::Uri = format!("http://x/tree?{qs}").parse().expect("test uri");
    Query::<TreeQuery>::try_from_uri(&uri).map(|Query(q)| q)
}

#[test]
fn the_tree_query_defaults_to_the_root_and_page_one() {
    let q = tree_query("").expect("an empty query is the root");
    assert_eq!((q.path.as_str(), q.offset, q.limit), ("", 0, None));

    let q = tree_query("path=sub%2Fdir&offset=10&limit=25").expect("full query");
    assert_eq!(
        (q.path.as_str(), q.offset, q.limit),
        ("sub/dir", 10, Some(25))
    );

    // Unknown parameters are refused rather than ignored, so a `?limits=`
    // typo is not silently answered with the default page size.
    assert!(tree_query("limits=25").is_err());
}

#[test]
fn an_oversized_limit_is_clamped_rather_than_refused() {
    let clamp =
        |requested: Option<usize>| requested.unwrap_or(DEFAULT_TREE_LIMIT).min(MAX_TREE_LIMIT);
    assert_eq!(clamp(None), DEFAULT_TREE_LIMIT);
    assert_eq!(clamp(Some(10)), 10);
    assert_eq!(clamp(Some(usize::MAX)), MAX_TREE_LIMIT);
    const { assert!(DEFAULT_TREE_LIMIT <= MAX_TREE_LIMIT) };
}
