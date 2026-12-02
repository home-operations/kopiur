//! What an action hands back: the created-object references, the stamped-request
//! receipt, and the notes that explain an outcome the caller did not expect.

use kube::api::Api;

use kopiur_api::Snapshot;
use kopiur_api::consts::DELETION_HELD_CONDITION;
use kopiur_ops::suspend::SuspendReport;
use kopiur_ops::{OpsError, scope_suffix};

use kopiur_ui_model::views::{ActionReceipt, SnapshotRefView};

use crate::api::problem::{ApiError, problem};

/// The `OpsError` a missing object produces, so a 404 raised here renders exactly
/// like a 404 the apiserver produced.
pub(super) fn not_found(
    kind: &'static str,
    plural: &'static str,
    namespace: &str,
    name: &str,
) -> OpsError {
    OpsError::NotFound {
        kind,
        plural,
        name: name.to_string(),
        scope: scope_suffix(Some(namespace)),
        scope_flag: format!(" -n {namespace}"),
    }
}

/// A just-created object as the wire reference the SPA links to.
///
/// Generic over the kind because `Snapshot` and `Restore` need the identical
/// treatment and a second hand-written copy is how the two would drift.
///
/// The two absent-metadata cases are deliberately not symmetric. A missing
/// namespace is *recoverable*: the action ran in exactly one namespace, so
/// `fallback_namespace` is not a guess, it is the answer. A missing name is not
/// — there is nothing to substitute, and `{"name": ""}` would hand the SPA a
/// link that resolves to nothing. The apiserver always echoes a name on a
/// created object, so this is unreachable in practice; making it an `internal`
/// problem keeps the one impossible state from degrading into a wrong answer.
pub(super) fn created_ref<K: kube::Resource<DynamicType = ()>>(
    object: &K,
    fallback_namespace: &str,
) -> Result<SnapshotRefView, ApiError> {
    let meta = object.meta();
    let name = meta.name.clone().ok_or_else(|| {
        problem(
            500,
            "internal",
            format!(
                "kopiur-ui created a {} but the API server returned it without a name.",
                K::kind(&())
            ),
            "This is unexpected; kopiur-ui cannot link to the new object.",
            "the object was probably created, so check the namespace before retrying, and \
             report this at https://github.com/home-operations/kopiur/issues",
        )
    })?;

    Ok(SnapshotRefView {
        namespace: meta
            .namespace
            .clone()
            .unwrap_or_else(|| fallback_namespace.to_string()),
        name,
    })
}

/// A receipt for an action that stamped a request rather than creating anything.
pub(super) fn requested(
    kind: impl Into<String>,
    requested_at: String,
    note: Option<String>,
) -> ActionReceipt {
    ActionReceipt {
        kind: kind.into(),
        created: Vec::new(),
        requested_at: Some(requested_at),
        note,
    }
}

// --- string -> closed enum --------------------------------------------------

/// The note explaining that a just-deleted `Snapshot` is being held back.
///
/// One re-read, best effort. The delete already succeeded, so a failure here
/// costs the caller an explanation, not the action — reporting a 500 for it would
/// claim the deletion failed when it did not. It is logged rather than swallowed.
pub(super) async fn deletion_hold_note(api: &Api<Snapshot>, name: &str) -> Option<String> {
    let snapshot = match api.get_opt(name).await {
        Ok(found) => found?,
        Err(e) => {
            tracing::warn!(
                error = %e,
                snapshot = name,
                "deletion accepted, but re-reading the Snapshot failed; cannot report a \
                 mass-deletion hold"
            );
            return None;
        }
    };
    hold_note(&snapshot)
}

/// **Pure.** The note for a `Snapshot` the mass-deletion breaker is holding.
///
/// Split from the re-read so the *decision* is fixture-testable: this string is
/// what the SPA renders as the answer to "the snapshot is still there, why?",
/// and a receipt that lost it would leave a `202` looking like a completed
/// deletion. The condition is [`DELETION_HELD_CONDITION`] at `True` — the same
/// condition the controller writes and `kubectl kopiur` reads, not a second
/// opinion about what "held" means.
pub(super) fn hold_note(snapshot: &Snapshot) -> Option<String> {
    let held = snapshot
        .status
        .as_ref()
        .map(|s| s.conditions.as_slice())
        .unwrap_or_default()
        .iter()
        .any(|c| c.type_ == DELETION_HELD_CONDITION && c.status == "True");

    held.then(|| {
        "deletion is held by the repository's mass-deletion breaker; a cluster admin can \
         release it with the allow-mass-deletion annotation"
            .to_string()
    })
}

/// What the flip actually did, including "nothing" — an idempotent no-op is a
/// success the caller should be able to tell apart from a change.
pub(super) fn suspend_note(report: &SuspendReport) -> String {
    let scope = report
        .namespace
        .as_deref()
        .map(|ns| format!(" in namespace {ns}"))
        .unwrap_or_default();
    let verb = if report.desired {
        "suspended"
    } else {
        "resumed"
    };
    if report.previous == report.desired {
        format!(
            "{}/{}{scope} was already {verb}; nothing was changed",
            report.kind, report.name
        )
    } else {
        format!("{}/{}{scope} is now {verb}", report.kind, report.name)
    }
}
