//! Snapshot delete idempotency, multi-id delete, and incomplete
//! (checkpoint) manifests in listings (#477).

use super::*;

#[tokio::test]
async fn snapshot_delete_is_idempotent_when_already_absent() {
    // Regression (retention e2e, 2026-06-12): kopia dedups identical-content
    // manifests, so multiple Snapshot CRs can pin one kopia id; the SECOND
    // prune-delete sees `no snapshots matched <id>` (exit 1). That is the GOAL
    // state — it must be success, or the CR wedges in `Deleting` forever.
    let s = shim(
        r#"#!/bin/sh
echo "error deleting snapshots by root ID abc: no snapshots matched abc" 1>&2
exit 1
"#,
    );
    let client = client_for(&s);
    client.snapshot_delete("abc").await.unwrap();

    // Any OTHER delete failure still surfaces (the idempotency match is exact).
    let s = shim(
        r#"#!/bin/sh
echo "error deleting snapshots: access denied" 1>&2
exit 1
"#,
    );
    let client = client_for(&s);
    let err = client.snapshot_delete("abc").await.unwrap_err();
    assert!(matches!(err, KopiaError::NonZeroExit { .. }));
}

// --- #477: incomplete (checkpoint / canceled) manifests -------------------

/// One complete and one checkpoint entry, the shape kopia 0.23 emits from
/// `snapshot list --json` without `--incomplete` (see fixtures_parse.rs).
const LIST_WITH_CHECKPOINT: &str = r#"[
 {"id":"done","source":{"host":"h","userName":"u","path":"/d"},"startTime":"2026-09-17T18:00:00Z","endTime":"2026-09-17T18:01:00Z"},
 {"id":"ckpt","source":{"host":"h","userName":"u","path":"/d"},"startTime":"2026-09-17T18:55:54Z","endTime":"2026-09-17T19:00:00Z","incomplete":"checkpoint","rootEntry":{"summ":{"incomplete":"checkpoint"}}}
]"#;

fn list_shim() -> Shim {
    shim(&format!(
        "#!/bin/sh\ncat <<'EOF'\n{LIST_WITH_CHECKPOINT}\nEOF\n"
    ))
}

#[tokio::test]
async fn snapshot_lists_are_complete_only_by_default() {
    let s = list_shim();
    let client = client_for(&s);
    let ids =
        |v: Vec<kopiur_kopia::SnapshotListEntry>| v.into_iter().map(|e| e.id).collect::<Vec<_>>();
    assert_eq!(ids(client.snapshot_list(None).await.unwrap()), ["done"]);
    assert_eq!(ids(client.snapshot_list_all().await.unwrap()), ["done"]);
    assert_eq!(
        ids(client.snapshot_list_all_with_incomplete().await.unwrap()),
        ["done", "ckpt"],
        "the presence listing keeps every manifest id"
    );
}

#[tokio::test]
async fn snapshot_delete_many_is_one_invocation_with_every_id() {
    let s = argv_gate_shim("snapshot delete a b c --delete");
    let client = client_for(&s);
    client
        .snapshot_delete_many(&["a".into(), "b".into(), "c".into()])
        .await
        .unwrap();
}

/// A multi-id delete with one absent id commits NOTHING (kopia's write session
/// only flushes on success — verified against a real 0.23.1 repository), yet
/// its stderr carries the very `no snapshots matched` text the single-id
/// [`KopiaClient::snapshot_delete`] treats as "already gone". The bulk call
/// must surface it, or a batch would report success having deleted nothing.
#[tokio::test]
async fn snapshot_delete_many_never_swallows_no_snapshots_matched() {
    let s = shim(
        r#"#!/bin/sh
echo "Deleting snapshot a of u@h:/d at 2026-09-17 18:00:00 UTC..." 1>&2
echo "error deleting snapshots by root ID b: no snapshots matched b" 1>&2
exit 1
"#,
    );
    let client = client_for(&s);
    let err = client
        .snapshot_delete_many(&["a".into(), "b".into()])
        .await
        .unwrap_err();
    assert!(matches!(err, KopiaError::NonZeroExit { .. }));
}
