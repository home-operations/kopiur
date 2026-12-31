//! The restore flows: whole-root and stream restores of a resolved snapshot,
//! with the stale-id self-heal. Partial restores live in [`partial`], in-Job
//! selector resolution in [`resolve`].

pub(crate) mod partial;
pub(crate) mod resolve;

use kopiur_kopia::{KopiaErrorClass, ReadSession, SnapshotSource};

use kopiur_mover::batch_delete::HealRefusal;
use kopiur_mover::error::{KopiaOp, MoverError, Result};
use kopiur_mover::status::{StatusReporter, StatusUpdate};
use kopiur_mover::workspec::{
    RestoreOp, RestoreScope, RestoreSelection, SnapshotAnchor, restore_scope,
};

use crate::flow::connect::FlowRoute;
use crate::flow::heal::live_id_for_heal;
use crate::flow::restore::partial::restore_selected_paths;
use crate::flow::restore::resolve::{
    list_selected, no_snapshot, parse_as_of, resolve_and_restore, selector_filter,
};

/// Run a filesystem or stream restore — shared by [`Operation::Restore`] and
/// [`Operation::PartialRestore`]; how much of the snapshot is restored is read
/// off the op by `restore_snapshot` (`RestoreScope`). The one place the
/// repository read is recorded, so no destination or source kind can miss it;
/// the timing is `run_to_terminal`'s, which also sees the failures.
pub(crate) async fn run_restore<R: FlowRoute>(
    client: &ReadSession<R>,
    op: &RestoreOp,
    reporter: &StatusReporter,
) -> Result<StatusUpdate> {
    let update = restore_to_destination(client, op, reporter).await?;
    Ok(update.with_restored_repository(op.repository.as_ref()))
}

async fn restore_to_destination<R: FlowRoute>(
    client: &ReadSession<R>,
    op: &RestoreOp,
    reporter: &StatusReporter,
) -> Result<StatusUpdate> {
    // Where the bytes GO is decided first: a stream restore never touches a
    // filesystem, so it does not share the mounted-target machinery below.
    if let kopiur_mover::workspec::RestoreOutput::Stream(consumer) =
        kopiur_mover::workspec::restore_output(op)
    {
        return restore_stream(client, op, consumer).await;
    }
    // Exactly one source kind (externally tagged): a controller-resolved id,
    // or an in-Job selector to resolve here. Exhaustive — a new variant
    // can't compile until handled.
    match &op.source {
        RestoreSelection::Snapshot(id) => {
            // The recorded id can be STALE — kopia rewrites a snapshot's
            // manifest id on pin (`UpdateSnapshot`), so a snapshotRef/identity
            // restore of a snapshot pinned before this fix points at a deleted
            // manifest. On a not-found, self-heal by re-resolving the live id
            // from the snapshot's stable identity (source path + start time).
            let restored_id = restore_snapshot(client, op, id).await?;
            // Restore's terminal success phase is `Completed`, not `Succeeded`
            // (the Snapshot phase) — the Restore CRD enum rejects `Succeeded`.
            Ok(StatusUpdate::completed(&restored_id, chrono::Utc::now()))
        }
        // Object-store `fromPolicy`/`identity`-without-id: the controller
        // can't list the backend in-process, so resolve "latest" (offset/asOf)
        // here, where the mover reaches every backend.
        RestoreSelection::Resolve(sel) => resolve_and_restore(client, op, sel, reporter).await,
    }
}

/// Restore `snapshot_id`, self-healing a stale id. kopia rewrites a snapshot's
/// manifest id on pin (`UpdateSnapshot`), so a snapshotRef/identity restore of a
/// pinned snapshot created before this fix can name a deleted manifest. On a
/// `NotFound`, re-resolve the live id from the snapshot's stable anchors
/// ([`RestoreOp::anchor`]) and retry once. Returns the id actually restored (for
/// `status.logTail`).
/// Restore ONE virtual file out of a snapshot straight into a command's stdin.
///
/// Resolves the snapshot to its ROOT OBJECT id (not the manifest id — kopia's
/// `<root>/<name>` sub-path form only accepts the former; a manifest id fails with
/// "parent is not a directory") and streams `kopia show <root>/<fileName>` into the
/// exec. Both halves must succeed: a `psql` that died halfway leaves a half-loaded
/// database, and calling that a completed restore would be worse than failing.
pub(crate) async fn restore_stream<R: FlowRoute>(
    client: &ReadSession<R>,
    op: &RestoreOp,
    consumer: &kopiur_mover::workspec::StreamExecSpec,
) -> Result<StatusUpdate> {
    // The controller resolves a streamExec restore to a concrete snapshot before
    // the Job, so `Resolve` here is a fallback. It shares the selector resolution
    // (and the strict, terminal `asOf` parse) with `resolve_and_restore`, but has
    // no wait loop and no pre-restore pin: that pin goes through the
    // StatusReporter, which this path does not carry. `onMissingSnapshot` is not
    // honored here either; no match always fails `RestoreNoSnapshot`.
    let snapshot_id = match &op.source {
        RestoreSelection::Snapshot(id) => id.clone(),
        RestoreSelection::Resolve(sel) => {
            let filter = selector_filter(sel);
            let cutoff = parse_as_of(sel)?;
            list_selected(client, &filter, cutoff, sel.offset)
                .await?
                .ok_or_else(|| no_snapshot(R::VISIBILITY, &filter))?
                .id
        }
    };

    // The sub-path form needs the ROOT ENTRY object id, so look the snapshot up.
    let (snapshot_id, root_obj) =
        stream_root_object(client, op, &snapshot_id, &consumer.file_name).await?;
    let object_id = format!("{root_obj}/{}", consumer.file_name);

    // The write-timeout case that matters most: on a stream RESTORE we are the
    // writer, piping `kopia show` into the consumer's stdin, and a `psql` applying
    // one enormous statement legitimately backpressures past kube's 295 s default.
    let kube_client = kopiur_mover::stream::exec_client().await?;
    kopiur_mover::stream::restore_into_pod(&kube_client, client, consumer, &object_id).await?;
    Ok(StatusUpdate::completed(&snapshot_id, chrono::Utc::now()))
}

/// Resolve `snapshot_id` to its ROOT ENTRY object id, self-healing a stale id
/// through the snapshot's stable anchor.
///
/// Two fixes over the naive lookup this replaces (#451):
///
/// 1. **The anchor self-heal.** kopia REWRITES a snapshot's manifest id when the
///    snapshot is pinned (`UpdateSnapshot`), so the id the controller pinned into
///    `status.resolved` can name a manifest that no longer exists. Every other
///    id-consuming path in the mover already heals through
///    [`RestoreOp::anchor`] (`restore_with_heal`, `delete_one`); the stream path
///    did not, so a `streamExec` restore of a pinned snapshot failed with "could
///    not be resolved to a root object" and no hint that pinning was the cause.
///    The heal goes through [`live_id_for_heal`], so it inherits the same
///    data-safety gate as every other heal: no PARSEABLE `start_time`, no heal
///    (a path-only match could be the identity's next backup).
/// 2. **The listing is scoped.** This used `snapshot_list_all()` — every snapshot
///    in the repository, for every source, only to find one id. On a shared
///    repository holding thousands of manifests that is a large listing decoded
///    for nothing, and it makes the operation's cost depend on OTHER policies'
///    history. `snapshot_list(Some(&source))` asks kopia for the one identity.
///
/// Returns the id actually resolved (which may differ from the one passed in) so
/// the caller records the manifest it really read.
pub(crate) async fn stream_root_object<R: FlowRoute>(
    client: &ReadSession<R>,
    op: &RestoreOp,
    snapshot_id: &str,
    file_name: &str,
) -> Result<(String, String)> {
    // Scope the listing to the snapshot's own identity when the anchor carries
    // one; fall back to the unscoped listing only when it does not (an anchor
    // captured before identity was recorded), because a filter built from an
    // EMPTY path/identity matches nothing rather than everything.
    let listed = match anchor_source_filter(&op.anchor) {
        Some(source) => client.snapshot_list(Some(&source)).await,
        None => client.snapshot_list_all().await,
    }
    .map_err(|source| MoverError::Kopia {
        op: KopiaOp::RestoreSnapshotList,
        source,
    })?;

    if let Some(obj) = root_object_of(&listed, snapshot_id) {
        return Ok((snapshot_id.to_string(), obj));
    }

    // Stale id: re-resolve the live manifest from the stable anchor.
    let why = match live_id_for_heal(client, &op.anchor, snapshot_id, "stream-restore").await {
        Ok(live) => match root_object_of(&listed, &live) {
            Some(obj) => return Ok((live, obj)),
            None => HealRefusal::no_match(R::VISIBILITY),
        },
        Err(why) => why,
    };
    Err(MoverError::StreamExecFailed {
        detail: format!(
            "snapshot `{snapshot_id}` no longer exists in the repository, so `{file_name}` \
             could not be read; nothing was sent to the command. {why}"
        ),
    })
}

/// The root-entry object id of `snapshot_id` in `listed`, if present.
pub(crate) fn root_object_of(
    listed: &[kopiur_kopia::SnapshotListEntry],
    snapshot_id: &str,
) -> Option<String> {
    listed
        .iter()
        .find(|e| e.id == snapshot_id)
        .and_then(|e| e.root_entry.as_ref())
        .map(|r| r.obj.clone())
}

/// A kopia listing filter for an anchor's own identity, or `None` when the anchor
/// does not carry a complete one.
///
/// Fail-OPEN to the unscoped listing on purpose: a `SnapshotSource` built from a
/// partial anchor would filter on an EMPTY username/hostname and match nothing,
/// turning a cost optimization into a restore that cannot find its snapshot.
pub(crate) fn anchor_source_filter(anchor: &SnapshotAnchor) -> Option<SnapshotSource> {
    if anchor.source_path.is_empty() {
        return None;
    }
    let (user_name, host) = anchor.identity_filter()?;
    Some(SnapshotSource {
        user_name: user_name.to_string(),
        host: host.to_string(),
        path: anchor.source_path.clone(),
    })
}

/// Restore what `op` selects out of `snapshot_id` into the mounted target —
/// the whole snapshot root, or only `spec.selection.paths` (#689) — self-healing
/// a stale id either way. Returns the id actually restored. Exhaustive over
/// [`RestoreScope`], so a selection can never silently become a whole-root
/// restore (or the reverse).
pub(crate) async fn restore_snapshot<R: FlowRoute>(
    client: &ReadSession<R>,
    op: &RestoreOp,
    snapshot_id: &str,
) -> Result<String> {
    match restore_scope(op) {
        RestoreScope::WholeRoot => restore_with_heal(client, op, snapshot_id).await,
        RestoreScope::Paths(paths) => restore_selected_paths(client, op, snapshot_id, paths).await,
    }
}

/// Whole-root restore of `snapshot_id`, healing a stale id once on `NotFound`.
/// A refused heal is the actionable, still-`NotFound` [`MoverError::SnapshotIdGone`].
pub(crate) async fn restore_with_heal<R: FlowRoute>(
    client: &ReadSession<R>,
    op: &RestoreOp,
    snapshot_id: &str,
) -> Result<String> {
    let opts = op.restore_options();
    let restore = |id: String| async {
        let r = client.snapshot_restore_with(&id, &op.target_path, &opts);
        r.await.map(|()| id)
    };
    let kopia = |source| MoverError::Kopia {
        op: KopiaOp::SnapshotRestore,
        source,
    };
    match restore(snapshot_id.to_string()).await {
        Ok(id) => Ok(id),
        Err(e) if e.class() == KopiaErrorClass::NotFound => {
            match live_id_for_heal(client, &op.anchor, snapshot_id, "restore").await {
                Ok(live) => restore(live).await.map_err(kopia),
                Err(why) => Err(MoverError::SnapshotIdGone {
                    op: KopiaOp::SnapshotRestore,
                    snapshot_id: snapshot_id.to_string(),
                    why,
                    source: e,
                }),
            }
        }
        Err(e) => Err(kopia(e)),
    }
}
