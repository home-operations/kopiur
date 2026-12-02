//! The projected-credential Secret kernels: legacy per-run copies, stable
//! copies of finished Snapshots and idle Restores, and their guarded deletes.

use std::collections::HashSet;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Secret;
use kube::core::PartialObjectMeta;
use kube::{Api, ResourceExt};

use kopiur_api::restore::{Restore, RestorePhase, RestoreTarget};
use kopiur_api::snapshot::{Snapshot, SnapshotPhase};

use super::delete::{DeleteOutcome, delete_with_preconditions};
use crate::consts::{
    COMPONENT_LABEL, CREDS_COMPONENT, CREDS_SCOPE_CR, CREDS_SCOPE_LABEL, MANAGED_BY_LABEL,
    MANAGED_BY_VALUE, PROJECTED_AT_ANNOTATION, PROJECTED_FROM_ANNOTATION,
};

// Sibling items, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;

/// Metadata-only view of a credential Secret. Every guard in both creds kernels —
/// and [`delete_with_preconditions`] itself — reads only `ObjectMeta`, so the sweep
/// never needs a Secret's `.data`. Listing these instead of full `Secret`s keeps
/// hundreds of base64 `KOPIA_PASSWORD` / `AWS_SECRET_ACCESS_KEY` blobs off the wire
/// and out of the operator's heap on every pass, the same reason
/// [`crate::controllers`] watches referents as `PartialObjectMeta`.
pub(super) type SecretMeta = PartialObjectMeta<Secret>;

/// Floor (seconds) under which the creds kernels will not reap, regardless of the
/// operator's configured sweep min-age.
///
/// `min_age_secs` is a **shared** knob whose documented subject is the work-spec
/// ConfigMap, and it legally accepts `0`. An admin who zeroes it to drain
/// ConfigMaps faster must not thereby hand the creds kernels a zero-width guard on
/// the project→create-Job window, where a copy legitimately exists with no Job yet
/// (creds resolve at the top of the Snapshot reconcile; hooks and CSI staging can
/// sit between that and the Job).
pub const CREDS_MIN_AGE_FLOOR_SECS: i64 = 15 * 60;

/// The mover-Job name a legacy projected credential Secret was minted for —
/// its name minus a trailing `-creds-<digits>` — or `None` when the name does
/// not match the projected-copy shape at all. The sweep uses it purely as the
/// shape guard; in-use protection comes from the Jobs' actual `envFrom` refs.
pub fn legacy_creds_source_job(secret_name: &str) -> Option<&str> {
    let (job, idx) = secret_name.rsplit_once("-creds-")?;
    (!job.is_empty() && !idx.is_empty() && idx.bytes().all(|b| b.is_ascii_digit())).then_some(job)
}

/// Select the legacy per-run projected credential Secrets out of `secrets`
/// (see the module doc for the guard set). `live_creds_refs` is the
/// `(namespace, secret-name)` set of every credential Secret a live
/// kopiur-managed Job still loads via `envFrom` (see
/// [`job_env_from_secret_names`]) — the exact in-use test. `now_unix` is the
/// injected decision clock, mirroring [`sweep_candidates`].
pub fn legacy_creds_candidates<'a>(
    secrets: &'a [SecretMeta],
    live_creds_refs: &HashSet<(String, String)>,
    min_age_secs: i64,
    now_unix: i64,
) -> Vec<&'a SecretMeta> {
    secrets
        .iter()
        .filter(|s| is_legacy_creds_candidate(s, live_creds_refs, min_age_secs, now_unix))
        .collect()
}

/// Select the **stable per-CR** projected credential copies whose owning `Snapshot`
/// has finished — the steady-state creds reaper (#240).
///
/// This is the complement of [`legacy_creds_candidates`]: that kernel owns the
/// marker-LESS pre-#231 copies, this one owns the marker-BEARING copies. The two
/// partition the projected-creds population; neither ever selects the other's.
///
/// `terminal_snapshots` is the uid set of every `Snapshot` in a terminal phase.
/// Owning that set — rather than testing "no live Job loads it", which would be
/// simpler — is what keeps the kernel off the copies belonging to *long-lived* CRs
/// (`Maintenance`, `SnapshotPolicy` verification). Those sit idle between cron slots
/// with no live Job for hours, or weeks for a monthly verification tier; reaping
/// them would churn (delete → next run re-projects → delete) and would leave the
/// swept counter permanently non-zero, destroying the one signal that says this leak
/// is closed. Their copies are already bounded 1:1 by #234 and are not a leak.
///
/// It is also fail-CLOSED on the owner: a copy is reaped only when its owner is a
/// `Snapshot` we positively found *and* observed terminal. A partial or failed
/// Snapshot list therefore reaps nothing, rather than mistaking every owner for
/// "gone". Genuinely orphaned copies need no help from us — the ownerRef is valid
/// and same-namespace, so Kubernetes GC reaps them when the owner dies.
pub fn terminal_creds_candidates<'a>(
    secrets: &'a [SecretMeta],
    terminal_snapshots: &HashSet<String>,
    live_creds_refs: &HashSet<(String, String)>,
    min_age_secs: i64,
    now_unix: i64,
) -> Vec<&'a SecretMeta> {
    secrets
        .iter()
        .filter(|s| {
            is_terminal_creds_candidate(
                s,
                terminal_snapshots,
                live_creds_refs,
                min_age_secs,
                now_unix,
            )
        })
        .collect()
}

/// The kinds whose stable projected copies the sweep may reap. Every other
/// owner (`Maintenance`, `SnapshotPolicy`) is long-lived and re-uses its copy
/// between runs, so the sweep never touches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredsOwnerKind {
    /// A one-shot backup run: reapable once the `Snapshot` is terminal.
    Snapshot,
    /// A restore: reapable once the `Restore` is idle (see [`restore_is_idle`]).
    Restore,
}

impl CredsOwnerKind {
    /// The kind of a CONTROLLING owner of our API group, or `None` for any
    /// owner the sweep does not reap for.
    pub fn from_owner(
        o: &k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference,
    ) -> Option<Self> {
        let ours = o
            .api_version
            .split_once('/')
            .is_some_and(|(group, _)| group == kopiur_api::GROUP);
        if o.controller != Some(true) || !ours {
            return None;
        }
        match o.kind.as_str() {
            "Snapshot" => Some(Self::Snapshot),
            "Restore" => Some(Self::Restore),
            _ => None,
        }
    }
}

/// The reapable owner of ONE stable projected copy: its kind and uid, or `None`
/// when the Secret is not a stable projected copy at all, or its controlling
/// owner is not one the sweep reaps for. Shared by both stable-copy kernels so
/// they can never disagree on what a stable copy is.
fn stable_copy_owner(s: &SecretMeta) -> Option<(CredsOwnerKind, &str)> {
    let labels = s.metadata.labels.as_ref()?;
    if labels.get(MANAGED_BY_LABEL).map(String::as_str) != Some(MANAGED_BY_VALUE)
        || labels.get(COMPONENT_LABEL).map(String::as_str) != Some(CREDS_COMPONENT)
        // The marker is REQUIRED here — a marker-less copy is the legacy kernel's.
        || labels.get(CREDS_SCOPE_LABEL).map(String::as_str) != Some(CREDS_SCOPE_CR)
    {
        return None;
    }
    // Positively a projected copy (spares the kopia-UI credential mirrors and any
    // user Secret that happens to carry our labels).
    if !s
        .metadata
        .annotations
        .as_ref()
        .is_some_and(|a| a.contains_key(PROJECTED_FROM_ANNOTATION))
    {
        return None;
    }
    s.metadata
        .owner_references
        .as_ref()?
        .iter()
        .find_map(|o| CredsOwnerKind::from_owner(o).map(|kind| (kind, o.uid.as_str())))
}

/// Whether ONE stable copy is reapable (see [`terminal_creds_candidates`]). Early
/// returns keep each guard independently readable.
fn is_terminal_creds_candidate(
    s: &SecretMeta,
    terminal_snapshots: &HashSet<String>,
    live_creds_refs: &HashSet<(String, String)>,
    min_age_secs: i64,
    now_unix: i64,
) -> bool {
    // Controller-owned by a Snapshot of OUR api group that has finished. A
    // Restore-owned copy belongs to [`idle_restore_creds_candidates`]; a copy
    // owned by anything else (Maintenance, SnapshotPolicy) is not ours.
    let owned_by_terminal_snapshot = match stable_copy_owner(s) {
        Some((CredsOwnerKind::Snapshot, uid)) => terminal_snapshots.contains(uid),
        Some((CredsOwnerKind::Restore, _)) | None => false,
    };
    if !owned_by_terminal_snapshot {
        return false;
    }
    // The in-use test: any live kopiur Job still loading it via `envFrom`. The
    // mover reads creds ONLY this way (never a volume mount), so this is exact.
    let key = (s.namespace().unwrap_or_default(), s.name_any());
    if live_creds_refs.contains(&key) {
        return false;
    }
    creds_age_secs(s, now_unix) >= min_age_secs.max(CREDS_MIN_AGE_FLOOR_SECS)
}

/// How long ago the copy was last written, in seconds.
///
/// Prefers [`PROJECTED_AT_ANNOTATION`], which the projection re-stamps on every run.
/// `creationTimestamp` cannot answer this: a stable copy is refreshed in place, so
/// its creation time never resets and a Secret re-projected one second ago still
/// looks a month old. Copies written before that annotation existed have none — they
/// fall back to `creationTimestamp`, which for them is correct (a legacy copy was
/// written exactly once) and, being genuinely ancient, keeps them eligible.
fn creds_age_secs(s: &SecretMeta, now_unix: i64) -> i64 {
    s.metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get(PROJECTED_AT_ANNOTATION))
        .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
        .map(|t| now_unix - t.timestamp())
        .or_else(|| {
            s.metadata
                .creation_timestamp
                .as_ref()
                .map(|t| now_unix - t.0.as_second())
        })
        // Neither stamp (only possible for hand-built objects; the apiserver always
        // stamps creationTimestamp) → treat as brand new, never eligible.
        .unwrap_or(0)
}

/// Select the stable projected copies whose owning `Restore` is idle — the
/// backstop for the Restore reconciler's own reap (#812).
///
/// A `Restore` differs from a `Snapshot` in two ways that shape this kernel:
///
/// - A populator `Restore` is never "finished": it serves every PVC that names it,
///   so the owner test is [`restore_is_idle`] (no claim in flight), not a terminal
///   phase.
/// - A restore mover Job carries no TTL, so a FINISHED Job would shield its copy
///   forever under the Snapshot kernel's "any Job loads it" test. The in-use test
///   here is `active_creds_refs`: only Jobs that can still start a pod.
///
/// The age floor is measured from the `projected-at` annotation, which every
/// launch re-stamps, so a copy projected moments ago for a Job the Job list has
/// not shown yet is never a candidate. Fail-closed on the owner, like the
/// Snapshot kernel: a failed Restore list reaps nothing.
pub fn idle_restore_creds_candidates<'a>(
    secrets: &'a [SecretMeta],
    idle_restores: &HashSet<String>,
    active_creds_refs: &HashSet<(String, String)>,
    min_age_secs: i64,
    now_unix: i64,
) -> Vec<&'a SecretMeta> {
    secrets
        .iter()
        .filter(|s| {
            let owned_by_idle_restore = match stable_copy_owner(s) {
                Some((CredsOwnerKind::Restore, uid)) => idle_restores.contains(uid),
                Some((CredsOwnerKind::Snapshot, _)) | None => false,
            };
            owned_by_idle_restore
                && !active_creds_refs.contains(&(s.namespace().unwrap_or_default(), s.name_any()))
                && creds_age_secs(s, now_unix) >= min_age_secs.max(CREDS_MIN_AGE_FLOOR_SECS)
        })
        .collect()
}

/// Whether a `Restore` has no mover Job that could still load its projected copy.
///
/// A direct restore is idle once it is `Completed` or `Failed`. A populator
/// restore is idle when every claim it has recorded is settled; one with no
/// claims at all is idle. `Pending` counts as busy on purpose: a held or
/// retrying restore is about to launch, and the reconciler reaps for itself.
pub fn restore_is_idle(restore: &Restore) -> bool {
    use kopiur_api::RestoreClaimPhase as Claim;
    let status = restore.status.as_ref();
    match &restore.spec.target {
        RestoreTarget::Populator(_) => status.is_none_or(|st| {
            st.claims.values().all(|c| match c.phase.as_ref() {
                Some(Claim::Populated | Claim::AlreadyBound | Claim::Failed) => true,
                Some(Claim::Pending | Claim::Populating | Claim::Rebinding) | None => false,
                // Never reap off a phase this build cannot read.
                Some(Claim::Unknown(_)) => false,
            })
        }),
        RestoreTarget::Pvc(_) | RestoreTarget::PvcRef(_) | RestoreTarget::StreamExec(_) => {
            match status.and_then(|st| st.phase.as_ref()) {
                Some(RestorePhase::Completed | RestorePhase::Failed) => true,
                Some(RestorePhase::Pending | RestorePhase::Resolving | RestorePhase::Restoring)
                | None => false,
                Some(RestorePhase::Unknown(_)) => false,
            }
        }
    }
}

/// The uids of every idle `Restore` (see [`restore_is_idle`]).
pub(super) fn idle_restore_uids(restores: &[Restore]) -> HashSet<String> {
    restores
        .iter()
        .filter(|r| restore_is_idle(r))
        .filter_map(|r| r.uid())
        .collect()
}

/// The uids of every `Snapshot` that has finished — the owners whose projected
/// credential copies are dead weight. A terminal `Snapshot` never mints another
/// backup mover (the reconciler's one-shot discipline), so nothing will re-read its
/// copy; the CR itself lives on for the whole retention window because it owns the
/// kopia snapshot, which is precisely why ownerRef GC cannot bound the copy.
pub(super) fn terminal_snapshot_uids(snapshots: &[Snapshot]) -> HashSet<String> {
    snapshots
        .iter()
        .filter(|s| {
            // Exhaustive, NOT `SnapshotPhase::is_terminal()`: this set
            // deliberately EXCLUDES `Discovered`, which is terminal but never
            // had a mover run and so never had a projected credential copy to
            // reap. Collapsing the two would silently widen a reap set.
            match s.status.as_ref().and_then(|st| st.phase.as_ref()) {
                // `Unchanged` is terminal too — no further mover Job will ever
                // launch for it — so its projected credential copy is dead
                // weight the moment it lands. Omitting it leaks one Secret per
                // deduped run, forever, on exactly the workload this phase
                // exists for (a frequent schedule over static data): #240 all
                // over again.
                Some(
                    SnapshotPhase::Succeeded | SnapshotPhase::Failed | SnapshotPhase::Unchanged,
                ) => true,
                Some(
                    SnapshotPhase::Pending
                    | SnapshotPhase::Running
                    | SnapshotPhase::Deleting
                    | SnapshotPhase::Discovered,
                )
                | None => false,
                // Never reap a live credential off a phase this build cannot
                // read: a newer operator's run may still need it.
                Some(SnapshotPhase::Unknown(_)) => false,
            }
        })
        .filter_map(|s| s.uid())
        .collect()
}

/// The Secret names a Job's pods load via `envFrom` (containers and
/// initContainers). Pure so the extraction is unit-testable.
pub fn job_env_from_secret_names(job: &Job) -> Vec<String> {
    let Some(pod) = job.spec.as_ref().map(|s| &s.template.spec) else {
        return Vec::new();
    };
    let Some(pod) = pod.as_ref() else {
        return Vec::new();
    };
    pod.containers
        .iter()
        .chain(pod.init_containers.iter().flatten())
        .flat_map(|c| c.env_from.iter().flatten())
        .filter_map(|e| e.secret_ref.as_ref().map(|r| r.name.clone()))
        .collect()
}

/// Whether ONE Secret passes every legacy-copy guard (module doc). Early
/// returns keep each guard independently readable.
fn is_legacy_creds_candidate(
    s: &SecretMeta,
    live_creds_refs: &HashSet<(String, String)>,
    min_age_secs: i64,
    now_unix: i64,
) -> bool {
    let Some(labels) = s.metadata.labels.as_ref() else {
        return false;
    };
    if labels.get(MANAGED_BY_LABEL).map(String::as_str) != Some(MANAGED_BY_VALUE)
        || labels.get(COMPONENT_LABEL).map(String::as_str) != Some(CREDS_COMPONENT)
        || labels.contains_key(CREDS_SCOPE_LABEL)
    {
        return false;
    }
    let projected = s
        .metadata
        .annotations
        .as_ref()
        .is_some_and(|a| a.contains_key(PROJECTED_FROM_ANNOTATION));
    if !projected {
        return false;
    }
    let name = s.name_any();
    if legacy_creds_source_job(&name).is_none() {
        return false;
    }
    let ns = s.namespace().unwrap_or_default();
    if live_creds_refs.contains(&(ns, name)) {
        return false;
    }
    creds_age_secs(s, now_unix) >= min_age_secs.max(CREDS_MIN_AGE_FLOOR_SECS)
}

/// Delete the classified projected-credentials Secrets; returns the count deleted.
/// `kind` names the classification for the logs (both creds kernels feed this). A
/// 403 names the Helm flag whose grant carries the delete verb (degrade, don't
/// crash).
pub(super) async fn delete_secret_victims(
    client: &kube::Client,
    victims: Vec<&SecretMeta>,
    kind: &str,
) -> usize {
    let mut deleted = 0;
    for s in victims {
        let ns = s.namespace().unwrap_or_default();
        let name = s.name_any();
        let api: Api<Secret> = Api::namespaced(client.clone(), &ns);
        match delete_with_preconditions(&api, &name, s.uid(), s.resource_version()).await {
            Ok(DeleteOutcome::Deleted) => {
                deleted += 1;
                tracing::info!(secret = %name, namespace = %ns, kind,
                    "deleted projected credentials Secret");
            }
            Ok(DeleteOutcome::Spared) => {}
            Ok(DeleteOutcome::Forbidden) => {
                tracing::warn!(secret = %name, namespace = %ns, kind,
                    flag = crate::consts::CREDENTIAL_PROJECTION_FLAG,
                    "not allowed to delete projected credentials Secret (credentialProjection \
                     was likely turned off). Fix: re-enable it or delete the copies by hand");
            }
            Err(e) => {
                tracing::warn!(secret = %name, namespace = %ns, kind, error = %e,
                    "projected credentials Secret delete failed (skipped)");
            }
        }
    }
    deleted
}
