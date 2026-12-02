//! Periodic sweep for **LEGACY per-run work-spec ConfigMaps** (#224).
//!
//! Current operator versions embed the mover work spec in the Job's pod env —
//! a run is exactly ONE object, cleaned up by its `ttlSecondsAfterFinished`,
//! and no per-run ConfigMap exists at all. Earlier versions instead mounted
//! the spec from a sidecar ConfigMap owner-referenced to a long-lived CR
//! (`Snapshot`/`SnapshotPolicy`/…) with no delete path: the Job self-reaped
//! via its TTL, the ConfigMap had no TTL mechanism, and one accumulated per
//! run, forever — clusters held hundreds (one per historical backup).
//!
//! This module heals upgraded clusters: a leader-only background task
//! periodically lists the kopiur-managed ConfigMaps and deletes the stale
//! work-spec ones. The decision kernel ([`sweep_candidates`]) is pure and
//! conservative — a ConfigMap is only an orphan when ALL of these hold:
//!
//! 1. labelled `app.kubernetes.io/managed-by=kopiur` (server-side pre-filtered,
//!    re-checked here),
//! 2. its `data` carries the work-spec key ([`crate::jobs::WORK_SPEC_FILE`]) —
//!    positively identifying a mover work-spec against every other
//!    kopiur-managed ConfigMap (projected creds, dashboards, …),
//! 3. its `data` does NOT carry a bootstrap result
//!    ([`kopiur_mover::bootstrap::RESULT_CONFIGMAP_KEY`]) — the bootstrap/probe
//!    flow writes `result.json` into its work-spec ConfigMap and consumes it
//!    after the Job is gone; racing that read could make a completed bootstrap
//!    look result-less,
//! 4. no same-named Job exists in its namespace — a pending/running run always
//!    has its Job (the Job is applied immediately after the ConfigMap), and
//! 5. it is older than `min_age_secs` — closing the ConfigMap-applied-before-Job
//!    window and any controller-crash-mid-spawn gap.
//!
//! The CLI's browse-session ConfigMap is additionally safe by construction: it
//! is owned by its session Job, so it either has a live Job (guard 4) or is
//! already being cascade-deleted with it.
//!
//! # Legacy per-run projected credential Secrets (#231)
//!
//! The same structural bug had a sibling: pre-#231 versions named projected
//! credential copies after the per-run mover Job (`{job}-creds-{idx}`), so
//! every recurring run (Maintenance, verification) minted a NEW Secret owned
//! by its long-lived CR — accumulating live credential copies forever. Current
//! versions use a stable per-CR name (refreshed in place; marked with
//! [`crate::consts::CREDS_SCOPE_LABEL`]). The same sweep pass heals upgraded
//! clusters via a second conservative kernel ([`legacy_creds_candidates`]):
//! a Secret is a legacy copy only when ALL of these hold:
//!
//! 1. labelled `app.kubernetes.io/managed-by=kopiur` AND
//!    `app.kubernetes.io/component=credentials` (server-side pre-filtered,
//!    re-checked),
//! 2. it carries [`crate::consts::PROJECTED_FROM_ANNOTATION`] — positively a
//!    projected copy (spares the kopia-UI credential mirrors and any user
//!    Secret),
//! 3. it does NOT carry the [`crate::consts::CREDS_SCOPE_LABEL`] marker — the
//!    marker identifies stable-named copies, which belong to the third kernel
//!    below,
//! 4. its name parses as `{job}-creds-<digits>` (the per-run copy shape) and
//!    no live kopiur-managed Job in its namespace still loads it via `envFrom`
//!    — an exact in-use test read from the listed Jobs' pod templates, which
//!    covers movers whose Job name differs from the copy's prefix (a populate
//!    Restore's Job `{restore}-populate` loads `{restore}-creds-0`), and
//! 5. it is older than `min_age_secs` (never below [`CREDS_MIN_AGE_FLOOR_SECS`]).
//!
//! # Stable copies of finished Snapshots (#240)
//!
//! A stable per-CR name bounds the copy count per CR — but a `Snapshot` is
//! *itself* the per-run object, so `{snapshot}-creds-0` is still one live copy of
//! the repository credentials per backup, owner-ref'd to a CR that outlives its
//! mover Job by the entire retention window. #234 made the name stable and the
//! leak survived it untouched: the fix is lifetime, not naming. A copy's real life
//! is "while some mover Job can still load it via `envFrom`".
//!
//! [`terminal_creds_candidates`] is the steady-state reaper (the consuming CR's
//! reconciler gets there first; this is the backstop, and what heals the backlog on
//! upgrade). It is the exact complement of [`legacy_creds_candidates`] — that kernel
//! owns the marker-LESS copies, this one the marker-BEARING copies, and a unit test
//! pins that they partition. A stable copy is reapable only when it carries the
//! marker AND the projected-from annotation AND a controller ownerRef to a
//! `Snapshot` of our API group that we positively observed **terminal** AND no live
//! Job loads it AND it is older than the floor.
//!
//! Keying on the owner's *phase* rather than on "no Job loads it" is deliberate
//! twice over. It keeps the kernel off the copies of *long-lived* CRs (a
//! `Maintenance` cron, a `SnapshotPolicy` verification tier), which idle between
//! slots with no Job for hours or weeks — reaping those would churn and would leave
//! the swept counter permanently non-zero, destroying the very signal that says this
//! leak is shut. And it is safe for a run still in flight, whose creds are projected
//! before its hooks and CSI staging, either of which may requeue for a long time
//! before a Job exists at all.
//!
//! Deleting Secrets needs the `secrets` delete verb, which the chart grants
//! under `features.credentialProjection.enabled`. A 403 (the flag was turned
//! off after projection was used) degrades to a warning naming the flag.

mod batch_jobs;
mod creds;
mod delete;
mod groups;
mod pass;
mod work_spec;

pub use batch_jobs::{batch_job_sweep_candidates, finalizer_holding_snapshot_uids};
pub use creds::{
    CREDS_MIN_AGE_FLOOR_SECS, CredsOwnerKind, idle_restore_creds_candidates,
    job_env_from_secret_names, legacy_creds_candidates, legacy_creds_source_job, restore_is_idle,
    terminal_creds_candidates,
};
pub(crate) use delete::{DeleteOutcome, delete_with_preconditions};
pub use groups::{GROUP_MIN_AGE_FLOOR_SECS, group_snapshot_candidates};
pub use pass::{SweepOutcome, run_sweep, spawn_sweep};
pub use work_spec::sweep_candidates;

#[cfg(test)]
use creds::{SecretMeta, terminal_snapshot_uids};

#[cfg(test)]
mod tests;
