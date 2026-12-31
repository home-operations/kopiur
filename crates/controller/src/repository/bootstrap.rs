//! The mover-Job bootstrap state machine, once for both repository kinds
//! (WI-26; CTL-C-1). Generic over [`super::shared::RepoObject`]: the launch
//! ([`launch`], [`launch_job`]), the steady-state pass ([`steady`]), the result
//! read-back ([`finalize`]) and the failure family ([`failure`], [`outage`]),
//! what a kopia server changes about all of it ([`server`]),
//! plus the pure work-spec builder ([`work_spec`]) and the pure Job-annotation /
//! staleness helpers below.

use std::collections::BTreeMap;

use kube::Api;

use kopiur_api::backend::Backend;
use kopiur_mover::workspec::{MoverWorkSpec, Operation};

use super::shared::RepoObject;
use crate::context::Context;
use crate::health;

pub(crate) mod attempt;
pub(crate) mod failure;
pub(crate) mod finalize;
pub(crate) mod finished_job;
pub(crate) mod launch;
pub(crate) mod launch_creds;
pub(crate) mod launch_job;
pub(crate) mod outage;
pub(crate) mod server;
pub(crate) mod steady;
pub(crate) mod work_spec;

#[cfg(test)]
mod tests;

pub(crate) use launch::bootstrap_via_mover;

/// The fixed scope of one bootstrap pass: the reconciled object, its status
/// `Api`, the backend being bootstrapped and where its Job runs. Threaded
/// through the state machine instead of six positional arguments.
pub(crate) struct BootstrapScope<'a, R: RepoObject> {
    /// The reconciler's shared context.
    pub ctx: &'a Context,
    /// The repository CR (the pre-reconcile cache copy).
    pub repo: &'a R,
    /// Its name.
    pub name: &'a str,
    /// Where the bootstrap Job + result ConfigMap live
    /// ([`RepoObject::job_namespace`]).
    pub job_ns: &'a str,
    /// The `Api` its status is written through.
    pub api: &'a Api<R>,
    /// The backend being bootstrapped.
    pub backend: &'a Backend,
}

impl<R: RepoObject> Clone for BootstrapScope<'_, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<R: RepoObject> Copy for BootstrapScope<'_, R> {}

/// The epoch parameters to send to a bootstrap mover, or an empty set when there is
/// nothing to apply (#258). Pure; shared by both repository kinds, which have separate
/// work-spec builders.
///
/// A `ReadOnly` repository sends NOTHING. `kopia repository set-parameters` rewrites the
/// repository-global format blob and hard-errors outright on a read-only connection
/// (`unable to write blobcfg blob: ... storage is read-only`). It is the same hazard shape
/// as a consumer cluster clobbering the primary's maintenance owner, and gets the same
/// answer: a ReadOnly repository never mutates repository-global state. Admission rejects
/// the pairing as well, so this is defense in depth rather than the only guard.
pub(crate) fn epoch_parameters_for(
    read_only: bool,
    parameters: Option<&kopiur_api::repository::RepositoryParameters>,
) -> kopiur_mover::workspec::EpochParametersSpec {
    if read_only {
        return Default::default();
    }
    parameters
        .and_then(|p| p.epoch.as_ref())
        .map(kopiur_mover::workspec::EpochParametersSpec::from_api)
        .unwrap_or_default()
}

/// The blob retention to send to a bootstrap mover, or `None` when there is nothing to apply
/// (#332). Pure; shared by both repository kinds, exactly like [`epoch_parameters_for`].
///
/// `None` here means "leave the repository's retention alone" — it is NOT "disable". A
/// `ReadOnly` repository always sends `None`, for the same reason it sends no epoch
/// parameters: `set-parameters` hard-errors on a read-only connection.
pub(crate) fn blob_retention_for(
    read_only: bool,
    parameters: Option<&kopiur_api::repository::RepositoryParameters>,
) -> Option<kopiur_mover::workspec::BlobRetentionSpec> {
    if read_only {
        return None;
    }
    parameters
        .and_then(|p| p.blob_retention.as_ref())
        .and_then(kopiur_mover::workspec::BlobRetentionSpec::from_api)
}

/// The [`crate::consts::INTERNAL_CATALOG_WINDOW_ANNOTATION`] override, if it
/// names a window in `1..=MAX_RETURNED_SNAPSHOTS`. Anything else is ignored, so
/// the annotation can only ever shrink the window. Pure.
pub(crate) fn catalog_window_override(
    annotations: &std::collections::BTreeMap<String, String>,
) -> Option<u32> {
    let max = u32::try_from(kopiur_mover::bootstrap::MAX_RETURNED_SNAPSHOTS).unwrap_or(u32::MAX);
    let raw = annotations.get(crate::consts::INTERNAL_CATALOG_WINDOW_ANNOTATION)?;
    let window = raw
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|n| (1..=max).contains(n));
    if window.is_none() {
        // Ignoring is the safe direction (full window), but say so: a typo'd
        // e2e setup would otherwise silently exercise the uncapped path.
        tracing::debug!(
            value = %raw,
            max,
            "ignoring {} (not an integer in 1..=max)",
            crate::consts::INTERNAL_CATALOG_WINDOW_ANNOTATION
        );
    }
    window
}

/// Apply [`catalog_window_override`] to a bootstrap work spec (a no-op for any
/// other operation). Applied at the launch sites rather than threaded through
/// the work-spec builders, which never see the CR's metadata.
pub(crate) fn apply_catalog_window_override(
    spec: &mut MoverWorkSpec,
    annotations: &std::collections::BTreeMap<String, String>,
) {
    let Operation::BootstrapRepository(op) = &mut spec.operation else {
        // The bootstrap work-spec builders only ever produce this variant.
        debug_assert!(
            false,
            "catalog window override applied to a non-bootstrap op"
        );
        return;
    };
    op.max_returned_snapshots = catalog_window_override(annotations);
}

/// The metadata annotation stamped on every bootstrap Job: the `Repository`
/// generation the launch was FOR (see
/// [`crate::consts::BOOTSTRAP_GENERATION_ANNOTATION`]).
pub(crate) fn bootstrap_generation_annotation(generation: Option<i64>) -> BTreeMap<String, String> {
    generation
        .map(|g| {
            BTreeMap::from([(
                crate::consts::BOOTSTRAP_GENERATION_ANNOTATION.to_string(),
                g.to_string(),
            )])
        })
        .unwrap_or_default()
}

/// The metadata annotation stamped on a bootstrap Job with the password
/// Secret's `resourceVersion` read just before the launch (see
/// [`crate::consts::BOOTSTRAP_CREDENTIAL_VERSION_ANNOTATION`]). Empty when the
/// Secret had no readable version, so nothing is recorded from that Job.
pub(crate) fn bootstrap_credential_annotation(version: Option<&str>) -> BTreeMap<String, String> {
    version
        .filter(|v| !v.is_empty())
        .map(|v| {
            BTreeMap::from([(
                crate::consts::BOOTSTRAP_CREDENTIAL_VERSION_ANNOTATION.to_string(),
                v.to_string(),
            )])
        })
        .unwrap_or_default()
}

/// Is this terminal bootstrap Job stale evidence — launched for a generation
/// other than the live one, or before a re-initialize ack that is live now?
/// Pure decision for the recycle gate above.
///
/// Generation half:
/// * `None` stamp (a Job from a pre-annotation operator, mid-upgrade) ⇒ NOT
///   stale: fall through to the existing consume path rather than recycling a
///   result whose provenance we can't read.
/// * Unparseable stamp ⇒ stale (the annotation is controller-written; garbage
///   means something rewrote it, and a fresh bootstrap is the safe read).
/// * Stamp != live generation ⇒ stale.
///
/// Ack half (issue #435): applying an annotation does NOT bump
/// `metadata.generation`, so the generation comparison alone leaves a terminal
/// "reinitialize blocked" Job in place until the kube TTL reaps it — minutes of
/// the user staring at a `Failed` repository after doing exactly what the
/// condition told them to. `live_ack` is the VALID ack (`None` when absent or
/// non-matching); `stamped_ack` is what the Job was launched with.
///
/// The predicate is `live_ack.is_some() && live_ack != stamped_ack`, and the
/// `is_some()` guard is the load-bearing half: right after a SUCCESSFUL ack'd
/// re-initialize the new `uniqueId` makes the live valid ack `None` while the
/// good Job is still stamped with the old one — a bare `!=` would recycle that
/// Job and throw away the catalog listing nothing has consumed yet.
pub(crate) fn stale_bootstrap_job(
    stamped: Option<&str>,
    live_generation: Option<i64>,
    stamped_ack: Option<&str>,
    live_ack: Option<&str>,
) -> bool {
    if live_ack.is_some() && live_ack != stamped_ack {
        return true;
    }
    match (stamped, live_generation) {
        (None, _) | (_, None) => false,
        (Some(s), Some(live)) => s.parse::<i64>().map(|g| g != live).unwrap_or(true),
    }
}

/// The VALID `allow-reinitialize` ack on this object, or `None` — the value
/// [`stale_bootstrap_job`] and [`bootstrap_reinit_ack_annotation`] compare, and
/// the one stamped on a launched Job. "Valid" is [`health::create_gate`]'s
/// definition: it equals the pinned `status.uniqueId`.
pub(crate) fn valid_reinit_ack(
    gate: health::CreateGate,
    pinned_unique_id: Option<&str>,
) -> Option<&str> {
    match gate {
        health::CreateGate::Allowed {
            via_reinit_ack: true,
        } => pinned_unique_id,
        health::CreateGate::Allowed {
            via_reinit_ack: false,
        }
        | health::CreateGate::DisabledBySpec { .. }
        | health::CreateGate::PinnedOnceReady
        | health::CreateGate::Unsupported => None,
    }
}

/// The `allow-reinitialize` ack annotation stamped on a bootstrap Job, mirroring
/// [`bootstrap_generation_annotation`]. Empty map when the launch carried no
/// valid ack, so an ordinary bootstrap Job is byte-identical to pre-#435.
pub(crate) fn bootstrap_reinit_ack_annotation(ack: Option<&str>) -> BTreeMap<String, String> {
    ack.map(|a| {
        BTreeMap::from([(
            crate::consts::BOOTSTRAP_REINIT_ACK_ANNOTATION.to_string(),
            a.to_string(),
        )])
    })
    .unwrap_or_default()
}
