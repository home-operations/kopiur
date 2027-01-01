use super::*;

#[tokio::test]
async fn delete_one_skips_self_heal_when_anchor_has_no_start_time() {
    // Regression (data-loss fix, adversarial review): an anchor with a
    // source_path but NO start_time must never trigger the stale-id
    // self-heal, even though the path-only fallback WOULD uniquely
    // match another (unrelated, newer) snapshot at that path. The
    // shim records whether `snapshot list` (the self-heal's
    // re-resolution call) was ever invoked; it must NOT be.
    let marker_dir = tempfile::tempdir().unwrap();
    let marker = marker_dir.path().join("list-called");
    let s = shim(&format!(
        r#"#!/bin/sh
case "$*" in
  *"snapshot list"*)
    touch "{marker}"
    echo '[{{"id":"other","source":{{"host":"prod","userName":"mydb","path":"/pvc/db"}},"startTime":"2026-06-19T05:54:19Z","endTime":"2026-06-19T05:54:19Z"}}]'
    exit 0 ;;
  *"snapshot delete"*) exit 0 ;;
  *) exit 0 ;;
esac
"#,
        marker = marker.display()
    ));
    let client = s.session();
    let anchor = anchor_without_start_time("/pvc/db");
    delete_one(&client, "stale-id", &anchor)
        .await
        .expect("delete_one succeeds even with the gate closed");
    assert!(
        !marker.exists(),
        "snapshot list must never be called when the anchor has no start_time"
    );
}

#[tokio::test]
async fn delete_one_self_heals_when_anchor_has_start_time() {
    // With a start_time anchor, the pre-existing self-heal behavior is
    // preserved: a stale recorded id is healed to the live re-resolved
    // manifest and that one is deleted too.
    let s = shim(
        r#"#!/bin/sh
case "$*" in
  *"snapshot list"*)
    echo '[{"id":"live-id","source":{"host":"prod","userName":"mydb","path":"/pvc/db"},"startTime":"2026-06-19T05:54:19Z","endTime":"2026-06-19T05:54:19Z"}]'
    exit 0 ;;
  *"snapshot delete stale-id"*) exit 0 ;;
  *"snapshot delete live-id"*) exit 0 ;;
  *) echo "unexpected argv: $*" 1>&2; exit 9 ;;
esac
"#,
    );
    let client = s.session();
    let anchor = anchor_with_start_time("/pvc/db", "2026-06-19T05:54:19Z");
    delete_one(&client, "stale-id", &anchor)
        .await
        .expect("delete_one self-heals the live manifest and succeeds");
}

/// A kopia shim that appends every invocation's argv to a log, lists
/// `listed` ids as complete snapshots, and runs `delete_arm` (a `case`
/// arm body) for any `snapshot delete`.
fn logging_shim(log: &std::path::Path, listed: &[&str], delete_arms: &str) -> Shim {
    let entries = listed
                .iter()
                .map(|id| {
                    format!(
                        r#"{{"id":"{id}","source":{{"host":"prod","userName":"mydb","path":"/pvc/{id}"}},"startTime":"2026-06-19T05:54:19Z","endTime":"2026-06-19T05:54:19Z"}}"#
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
    shim(&format!(
        r#"#!/bin/sh
echo "$*" >> "{log}"
case "$*" in
  "snapshot list"*) echo '[{entries}]'; exit 0 ;;
{delete_arms}
  *) echo "unexpected argv: $*" 1>&2; exit 9 ;;
esac
"#,
        log = log.display(),
    ))
}

/// The kopia subcommands a shim saw, trailing common flags stripped.
fn invocations(log: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|l| {
            l.split(" --no-")
                .next()
                .unwrap_or_default()
                .trim()
                .to_string()
        })
        .collect()
}

fn batch(ids: &[&str]) -> SnapshotDeleteBatchOp {
    SnapshotDeleteBatchOp {
        items: ids
            .iter()
            .map(|id| SnapshotDeleteItem {
                uid: None,
                snapshot_id: (*id).into(),
                anchor: SnapshotAnchor::default(),
                owned_elsewhere: Vec::new(),
            })
            .collect(),
    }
}

/// The batch as the generic flow runs it, up to the Job's verdict.
async fn run_batch(s: &Shim, op: &SnapshotDeleteBatchOp) -> Result<StatusUpdate> {
    delete_batch(&s.session(), op, BatchScope::Storage, &async |_, _| Ok(()))
        .await?
        .verdict()?;
    Ok(StatusUpdate::succeeded(chrono::Utc::now()))
}

/// Issue #477: the whole batch costs ONE listing and ONE delete
/// process (one repository open each), however many members it has.
/// An already-absent member never reaches the argv, because one absent
/// id aborts kopia's all-or-nothing multi-id delete.
#[tokio::test]
async fn delete_batch_opens_the_repository_once_for_the_whole_batch() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = logging_shim(
        &log,
        &["a", "b", "c"],
        r#"  "snapshot delete a b c --delete"*) exit 0 ;;"#,
    );
    let update = run_batch(&s, &batch(&["a", "gone", "b", "c"]))
        .await
        .expect("every present member deleted; the absent one was already done");
    assert_eq!(update.phase.as_deref(), Some("Succeeded"));
    assert_eq!(
        invocations(&log),
        [
            "snapshot list --json --all",
            "snapshot delete a b c --delete"
        ]
    );
}

#[tokio::test]
async fn delete_batch_with_nothing_present_deletes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = logging_shim(&log, &[], "");
    run_batch(&s, &batch(&["gone"]))
        .await
        .expect("an already-absent member is success");
    assert_eq!(invocations(&log), ["snapshot list --json --all"]);
}

#[tokio::test]
async fn delete_batch_self_heals_a_stale_id_in_the_same_bulk_call() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = logging_shim(
        &log,
        &["a", "live"],
        r#"  "snapshot delete a live --delete"*) exit 0 ;;"#,
    );
    let mut op = batch(&["a", "stale"]);
    op.items[1].anchor = anchor_with_start_time("/pvc/live", "2026-06-19T05:54:19Z");
    op.items[1].anchor.username = Some("mydb".into());
    op.items[1].anchor.hostname = Some("prod".into());
    run_batch(&s, &op).await.expect("healed");
    assert_eq!(
        invocations(&log),
        [
            "snapshot list --json --all",
            "snapshot delete a live --delete"
        ]
    );
}

/// A listing that cannot open the repository fails the Job WITHOUT
/// fanning out one more repository open per member.
#[tokio::test]
async fn delete_batch_list_failure_deletes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = shim(&format!(
        "#!/bin/sh\necho \"$*\" >> \"{}\"\necho 'failed to open repository: unexpected EOF' 1>&2\nexit 1\n",
        log.display()
    ));
    let err = run_batch(&s, &batch(&["a", "b"]))
        .await
        .expect_err("the list failed");
    assert!(
        matches!(
            err,
            MoverError::Kopia {
                op: KopiaOp::BatchDeleteSnapshotList,
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(invocations(&log).len(), 1, "only the failed list ran");
}

/// A RETRYABLE bulk failure (the backend dropping connections, #477)
/// marks the chunk failed with no per-id fan-out, which would re-open
/// the struggling repository once per member.
#[tokio::test]
async fn delete_batch_retryable_bulk_failure_does_not_fan_out() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = logging_shim(
        &log,
        &["a", "b"],
        r#"  "snapshot delete"*) echo "failed to open repository: error loading indexes: unexpected EOF" 1>&2; exit 1 ;;"#,
    );
    let err = run_batch(&s, &batch(&["a", "b"]))
        .await
        .expect_err("the bulk delete failed");
    assert!(
        matches!(
            err,
            MoverError::BatchDeleteIncomplete {
                failed: 2,
                total: 2
            }
        ),
        "{err:?}"
    );
    assert_eq!(
        invocations(&log),
        ["snapshot list --json --all", "snapshot delete a b --delete"]
    );
}

/// A NON-retryable bulk failure (e.g. an id removed between the list
/// and the delete) committed nothing, so every id is retried alone with
/// the idempotent single delete. attempt-all-then-fail holds: a later
/// member is still attempted after an earlier one fails.
#[tokio::test]
async fn delete_batch_non_retryable_bulk_failure_falls_back_per_id() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = logging_shim(
        &log,
        &["bad", "vanished", "good"],
        r#"  "snapshot delete bad vanished good --delete"*) echo "error deleting snapshots by root ID vanished: no snapshots matched vanished" 1>&2; exit 1 ;;
  "snapshot delete bad --delete"*) echo "error deleting snapshots: access denied" 1>&2; exit 1 ;;
  "snapshot delete vanished --delete"*) echo "no snapshots matched vanished" 1>&2; exit 1 ;;
  "snapshot delete good --delete"*) exit 0 ;;"#,
    );
    let err = run_batch(&s, &batch(&["bad", "vanished", "good"]))
        .await
        .expect_err("one member really failed");
    assert!(
        matches!(
            err,
            MoverError::BatchDeleteIncomplete {
                failed: 1,
                total: 3
            }
        ),
        "{err:?}"
    );
    assert_eq!(
        invocations(&log),
        [
            "snapshot list --json --all",
            "snapshot delete bad vanished good --delete",
            "snapshot delete bad --delete",
            "snapshot delete vanished --delete",
            "snapshot delete good --delete",
        ]
    );
}

// --- MOV-1: the one gated heal step, `live_id_for_heal` ----------------------

use super::restore_selection::{HEAL_START, heal_shim};

/// Whether the shim saw a `snapshot list` (the heal's re-resolution call).
fn listed(log: &std::path::Path) -> bool {
    invocations(log)
        .iter()
        .any(|l| l.starts_with("snapshot list"))
}

#[tokio::test]
async fn live_id_for_heal_require_start_time_refuses_path_only_match() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = heal_shim(&log);
    // The listing holds exactly ONE other snapshot at the path, so the
    // matcher's path-only fallback WOULD pick it — the gate must not let it.
    let healed = live_id_for_heal(
        &s.session(),
        &anchor_without_start_time("/pvc/db"),
        "stale-id",
        "test",
    )
    .await;
    assert_eq!(healed, Err(HealRefusal::NoStartTime));
    assert!(!listed(&log), "a closed gate never re-lists");
}

#[tokio::test]
async fn live_id_for_heal_unparseable_start_time_is_closed() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = heal_shim(&log);
    let healed = live_id_for_heal(
        &s.session(),
        &anchor_with_start_time("/pvc/db", "not-a-timestamp"),
        "stale-id",
        "test",
    )
    .await;
    assert_eq!(
        healed,
        Err(HealRefusal::NoStartTime),
        "an unparseable start_time fails closed"
    );
    assert!(!listed(&log));
}

#[tokio::test]
async fn live_id_for_heal_matching_start_time_heals_to_a_different_id() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = heal_shim(&log);
    let anchor = anchor_with_start_time("/pvc/db", HEAL_START);
    assert_eq!(
        live_id_for_heal(&s.session(), &anchor, "stale-id", "test")
            .await
            .as_deref(),
        Ok("other")
    );
    // Resolving to the SAME id is not a heal: the original outcome stands.
    assert_eq!(
        live_id_for_heal(&s.session(), &anchor, "other", "test").await,
        Err(HealRefusal::NoMatch)
    );
}

#[test]
fn anchor_self_heal_allowed_requires_parseable_start_time() {
    assert!(!anchor_self_heal_allowed(&anchor_without_start_time("/p")));
    assert!(!anchor_self_heal_allowed(&anchor_with_start_time(
        "/p",
        "not-a-timestamp"
    )));
    assert!(!anchor_self_heal_allowed(&anchor_with_start_time("/p", "")));
    assert!(anchor_self_heal_allowed(&anchor_with_start_time(
        "/p", HEAL_START
    )));
    assert!(anchor_self_heal_allowed(&anchor_with_start_time(
        "/p",
        "2026-06-19T07:54:19+02:00"
    )));
}

#[tokio::test]
async fn delete_one_unparseable_start_time_skips_self_heal() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let s = heal_shim(&log);
    // `snapshot delete stale-id` reports NotFound in this shim; use a present
    // id so only the heal decision is under test.
    delete_one(
        &s.session(),
        "other",
        &anchor_with_start_time("/pvc/db", "garbage"),
    )
    .await
    .expect("the recorded id deletes");
    assert!(!listed(&log), "an unparseable start_time never heals");
}
