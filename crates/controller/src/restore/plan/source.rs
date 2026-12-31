//! The restore SOURCE: which mode it uses, what a missing snapshot means for it,
//! and the source-path hints and no-snapshot wording the mover's outcome maps to.

use kopiur_api::repository::CatalogVisibility;
use kopiur_api::{OnMissingSnapshot, RestoreSource};

/// Which source mode a restore uses, as a stable string (mirrors
/// `RestoreSource::kind_str`, re-derived through an exhaustive match so a new
/// variant must be handled here too).
pub fn source_mode(source: &RestoreSource) -> &'static str {
    match source {
        RestoreSource::SnapshotRef(_) => "SnapshotRef",
        RestoreSource::FromPolicy(_) => "FromPolicy",
        RestoreSource::Identity(_) => "Identity",
    }
}

/// The default `onMissingSnapshot` for a source mode when the spec doesn't set
/// it (ADR §4.6 / SKILL "Restores fail closed"): `fromPolicy` defaults to
/// `Continue` (deploy-or-restore), everything else fails closed (`Fail`).
///
/// `Continue` is only a safe guess where "none found" means there is none. A kopia
/// server leaves out what the login may not see without saying so, and an empty volume
/// reported as `Completed` over a hidden backup is data loss to whoever reads it. So
/// there `fromPolicy` fails too, unless the spec says `Continue`.
pub fn default_on_missing(
    source: &RestoreSource,
    visibility: CatalogVisibility,
) -> OnMissingSnapshot {
    match (source, visibility) {
        (RestoreSource::FromPolicy(_), CatalogVisibility::Full) => OnMissingSnapshot::Continue,
        (RestoreSource::FromPolicy(_), CatalogVisibility::AclScoped)
        | (RestoreSource::SnapshotRef(_) | RestoreSource::Identity(_), _) => {
            OnMissingSnapshot::Fail
        }
    }
}

/// Effective `onMissingSnapshot`: explicit spec value wins, else the per-mode
/// default.
pub fn effective_on_missing(
    spec: Option<OnMissingSnapshot>,
    source: &RestoreSource,
    visibility: CatalogVisibility,
) -> OnMissingSnapshot {
    spec.unwrap_or_else(|| default_on_missing(source, visibility))
}

/// The `Ready`/`Resolved` message for a DIRECT-target restore whose per-PVC
/// kopia source path could not be derived (review wave 2, finding 9). Pure.
///
/// `ambiguity` is the api-level what/why/fix from
/// [`kopiur_api::expand::restore_source_path`], whose "fix" says to set
/// `source.fromPolicy.sourcePath`. That advice is right for a CLAIM (re-create
/// the PVC to re-arm it), but a direct-target `Restore` is one-shot: `Failed` is
/// terminal at the reconcile guard and a spec edit is never re-read, so this
/// wrapper states the only recovery that actually exists — a NEW `Restore` —
/// rather than promising one the reconciler will not honor.
///
/// Which field to set depends on the source: `source.identity` has its own
/// `sourcePath`, and that one takes the recorded path.
pub fn direct_source_path_ambiguous_message(source: &RestoreSource, ambiguity: &str) -> String {
    let field = match source {
        RestoreSource::FromPolicy(_) => " with source.fromPolicy.sourcePath set",
        RestoreSource::Identity(_) => " with source.identity.sourcePath set",
        // Names one snapshot, so no path is ever derived for it.
        RestoreSource::SnapshotRef(_) => "",
    };
    format!(
        "{ambiguity} This Restore has failed and spec edits are not re-read: create a new \
         Restore{field}."
    )
}

/// The sentence appended to a "no snapshot matched" outcome when the kopia
/// source path was DERIVED rather than set (review wave 2, finding 3c). Pure +
/// exhaustive over [`RestoreSource`].
///
/// `Some` only for a `fromPolicy` source with no `sourcePath` override — the
/// derivation (`kopiur_api::expand::restore_source_path`) is then what chose the
/// path, from the TARGET PVC's name for a selector policy. A restore of a
/// selector-policy member into a differently-named PVC therefore derives a path
/// the repository has never seen, and the honest `SnapshotNotFound` (or the
/// empty volume under `Continue`) it gets says nothing about WHY unless this
/// names the derived path and the override that fixes it. `derived_path` is that
/// path as the POLICY names it, the form the override takes; absent when resolution
/// never got that far, or when the recorded path could not be read back.
///
/// `None` for every other source: `snapshotRef` names a snapshot outright, and
/// `identity` spells its own path, so a miss there is not a derivation problem.
pub fn derived_source_path_hint(
    source: &RestoreSource,
    derived_path: Option<&str>,
) -> Option<String> {
    let from_policy = match source {
        RestoreSource::FromPolicy(p) => p,
        RestoreSource::SnapshotRef(_) | RestoreSource::Identity(_) => return None,
    };
    if from_policy.source_path.is_some() {
        return None;
    }
    let path = match derived_path.filter(|p| !p.is_empty()) {
        Some(p) => format!("the kopia source path `{p}` was derived from the policy"),
        None => "the kopia source path was derived from the policy".to_string(),
    };
    Some(format!(
        "Note: {path}, using the target PVC's name. If the data was backed up under another \
         PVC, set spec.source.fromPolicy.sourcePath (e.g. /pvc/<member>) on a new Restore, or \
         use `kubectl kopiur restore --from-policy <policy> --source-path /pvc/<member> ...`."
    ))
}

/// Append [`derived_source_path_hint`] to `message` when it applies. Pure.
pub fn with_derived_source_path_hint(
    message: String,
    source: &RestoreSource,
    derived_path: Option<&str>,
) -> String {
    match derived_source_path_hint(source, derived_path) {
        Some(hint) => format!("{message} {hint}"),
        None => message,
    }
}

/// How the mover's in-Job `onMissingSnapshot: Fail` outcome
/// (`kopiur_mover::error::RestoreError::RestoreNoSnapshot`) begins on the wire —
/// its failure block classifies as the environmental `Unknown`, so the message
/// is the only signal. Pinned here and tripwired against the mover's `Display`
/// in the unit tests, so the two cannot drift silently.
pub const RESTORE_NO_SNAPSHOT_MESSAGE_PREFIX: &str = "no snapshot matched the restore source";

/// Whether a mover failure block says "no snapshot matched" — the deferred
/// (in-Job) `SnapshotNotFound`, which the controller only ever sees as a
/// `MoverJobFailed` claim with the mover's failure text. Pure.
pub fn mover_reported_no_snapshot(failure: Option<&kopiur_api::common::FailureBlock>) -> bool {
    failure.is_some_and(|f| f.message.starts_with(RESTORE_NO_SNAPSHOT_MESSAGE_PREFIX))
}
