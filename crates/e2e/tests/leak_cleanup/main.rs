//! e2e regression guards for the **work-spec ConfigMap leak** (#224, the "605
//! ConfigMaps" report): mover runs used to apply a work-spec `ConfigMap` +
//! `Job` pair, owner-referenced to a long-lived CR. The Job self-reaped via
//! `ttlSecondsAfterFinished`, but nothing ever deleted the ConfigMap — it lived
//! as long as its owner (a `Snapshot` CR is the durable backup record, a
//! `SnapshotPolicy`/`RepositoryReplication` is permanent), so one ConfigMap
//! accumulated per run, forever.
//!
//! The fix is structural, and both halves are guarded here:
//! 1. **No per-run ConfigMap exists at all** — the work spec rides the mover
//!    Job's own pod env, so a run is exactly ONE object whose TTL cleans up
//!    everything.
//! 2. **Orphan sweep** — a leader-only periodic pass reaps the LEGACY
//!    work-spec ConfigMaps left by pre-fix operator versions. The harness
//!    values (`deploy/e2e/values.yaml`) run it on a fast cadence.
//!
//! Plus the pin-consumption bug the audit surfaced: a stale terminal
//! `{name}-pin` Job satisfied the next pin toggle's "Job succeeded" check, so
//! the controller recorded `status.pinned = desired` WITHOUT running a mover —
//! kopia's real pin state silently diverged.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`. Skips gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

use kopiur_e2e::common;

use std::time::Duration;

use common::{cr, wait_phase};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{ConfigMap, Secret};
use kube::Api;
use kube::api::{DeleteParams, Patch, PatchParams, PostParams};

use kopiur_api::{Repository, Snapshot, SnapshotPolicy};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, consts, default_timeout, poll_interval, wait_until};

mod run_artifacts;
mod sweep;
