//! e2e: `Repository.spec.seed` (issue #380) — the disaster-recovery drill.
//!
//! #380's symptom: after losing a cluster you point a fresh `Repository` at a
//! surviving mirror, kopiur bootstraps it, reports `Ready`, and every restore
//! then resolves NOTHING — because "bootstrap" meant `repository create`, which
//! initializes an EMPTY repository over a backend that already holds years of
//! history (or, worse, next to it). `spec.seed` makes the rebuild copy the
//! history in first, and these scenarios drive the whole thing against a live
//! operator:
//!
//! 1. **Blob mode** — primary + policy + a real snapshot, mirrored by a
//!    `RepositoryReplication`, then a fresh repository seeded from the mirror
//!    with `seed.from.backend`. The proof is the last step: a `fromPolicy`
//!    `Restore` against the rebuilt repository resolves the ORIGINAL kopia
//!    snapshot id and Completes — the exact thing that returned nothing before
//!    the fix. Plus the two standing-field no-ops (`spec.seed` added to a live
//!    repository, and a seed over an already-initialized backend).
//! 2. **Migrate mode** — `seed.from.repository` against another repository CR
//!    with its OWN password, then a restore BY IDENTITY off the seeded copy.
//! 3. **Empty source** — a real kopia repository holding zero snapshots must
//!    NOT produce a `Ready` repository; asserted on the `Seeded=False` REASON
//!    and its remediation text, never on a phase.
//!
//! ## Mount paths (load-bearing)
//!
//! A seeding bootstrap mounts TWO filesystem repositories in ONE pod: this
//! repository at its own `backend.path`, and the seed source in the Job
//! builder's spare volume slot at the source's path. Two repositories both at
//! the default `/repo` would put two volumes on one `mountPath`, so every
//! scenario here pins distinct paths. kopia writes the repository at the PVC
//! *root* regardless of the mount path (the same fact tests/replication/ and
//! tests/snapshot_replication/ rely on), so a verifier over the same subpath
//! still reads it at the default `/repo`.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`. Skips gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

// `common` is shared by every e2e binary; from `tests/<bin>/main.rs` it sits one
// directory up.
#[path = "../common/mod.rs"]
mod common;
use common::*;

use std::time::{Duration, Instant};

use kube::api::{DeleteParams, ListParams, Patch, PatchParams};
use kube::{Api, Client, ResourceExt};

use kopiur_api::consts::{ORIGIN_LABEL, REPOSITORY_UID_LABEL};
use kopiur_api::{Repository, RepositoryReplication, Restore, Snapshot, SnapshotPolicy};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, consts, default_timeout, poll_interval, wait_until};

mod blob_seed;
mod migrate_seed;
/// In-pod mount path for a repository that is mounted beside another one as the
/// read-write side (the migrate-seeded repository, and the replication mirror).
const SECOND_REPO_PATH: &str = "/repo-dst";

/// Poll until the `Seeded` condition reaches `want_status`/`want_reason`,
/// returning it.
///
/// Asserting on the REASON rather than the phase is deliberate and is what the
/// #380 plan calls for: `Seeded=False` spans a healthy in-progress copy, three
/// different parks and five failure classes, all of which share a phase at one
/// time or another (`Initializing` while copying, `Degraded` between retries,
/// `Pending` while parked). The reason is the only stable answer, and it is the
/// same string `kubectl kopiur doctor` matches through the structural-gate
/// registry.
async fn wait_seeded<K>(
    api: &Api<K>,
    name: &str,
    want_status: &str,
    want_reason: &str,
) -> serde_json::Value
where
    K: kube::Resource + Clone + serde::de::DeserializeOwned + serde::Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    wait_until(
        &format!("{name} Seeded={want_status} ({want_reason})"),
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(api, name).await;
            let cond = s
                .get("conditions")
                .and_then(|c| c.as_array())
                .and_then(|a| {
                    a.iter().find(|c| {
                        c.get("type").and_then(|t| t.as_str()) == Some("Seeded")
                            && c.get("status").and_then(|t| t.as_str()) == Some(want_status)
                            && c.get("reason").and_then(|t| t.as_str()) == Some(want_reason)
                    })
                })
                .cloned();
            Ok(cond)
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{name} should report Seeded={want_status}/{want_reason}: {e}"))
}

/// The kopia identity recorded on a `Snapshot` (`status.snapshot.identity`) —
/// real operator output, which is the only honest source for "what would a
/// rebuilt cluster have to reproduce".
async fn snapshot_identity(api: &Api<Snapshot>, name: &str) -> serde_json::Value {
    status_json(api, name)
        .await
        .pointer("/snapshot/identity")
        .cloned()
        .unwrap_or_else(|| panic!("Snapshot {name} should pin status.snapshot.identity"))
}

/// A `Restore` into a fresh dynamically-provisioned PVC, reading `source` from
/// `repo`.
///
/// `onMissingSnapshot: Fail` is pinned deliberately. The `fromPolicy` DEFAULT is
/// `Continue` (deploy-or-restore), which turns "the repository holds nothing"
/// into a **Completed** restore of an empty volume — i.e. #380's symptom
/// wearing a green phase. Here the whole question is whether the seeded
/// repository really holds the history, so a resolution that finds nothing must
/// be loud.
fn restore_json(name: &str, repo: &str, source: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": repo },
            "source": source,
            "policy": { "onMissingSnapshot": "Fail" },
            "target": { "pvc": { "name": format!("{name}-dst"), "capacity": "1Gi", "accessModes": ["ReadWriteOnce"] } }
        }
    })
}
