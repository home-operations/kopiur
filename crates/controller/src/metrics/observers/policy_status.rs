//! Per-`SnapshotPolicy` observable gauges filtered by the `SnapshotPolicy`
//! store, and the pure reduction behind them. (Contrast `policy.rs`, whose
//! per-policy series are reductions of the `Snapshot` store grouped by
//! `spec.policyRef`.)

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use kube::ResourceExt;
use opentelemetry::metrics::Meter;

use kopiur_api::SnapshotPolicy;

use super::ResourceStores;
use crate::metrics::ns_name;

/// A policy OBJECT: `(namespace, name, uid)`. The UID keeps a policy deleted
/// and recreated under the same name from inheriting the old one's record.
pub(in crate::metrics) type PolicyKey = (String, String, String);

/// The verified timestamp (unix seconds) the SnapshotPolicy reconcile last
/// recorded per policy object — see [`register_policy_verified_timestamp`].
pub(in crate::metrics) type VerifiedRecords = HashMap<PolicyKey, i64>;

/// Lock the shared [`VerifiedRecords`], recovering from a poisoned mutex.
///
/// A poisoned lock means a recorder or a collection panicked mid-update. The
/// map holds plain timestamps with no invariant to break, and losing the
/// verification series for good would be far worse than carrying on, so the
/// poison is deliberately absorbed.
pub(in crate::metrics) fn lock_records(
    records: &Mutex<VerifiedRecords>,
) -> MutexGuard<'_, VerifiedRecords> {
    records
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The [`PolicyKey`] of a SnapshotPolicy.
pub(in crate::metrics) fn policy_key(p: &SnapshotPolicy) -> PolicyKey {
    (
        p.namespace().unwrap_or_default(),
        p.name_any(),
        p.uid().unwrap_or_default(),
    )
}

// Per-policy verification age (ADR-0005 §4): `time() - <this>` is how long ago
// the policy last passed a quick or deep verify, which is what staleness
// alerting fires on.
//
// The VALUE is unchanged: the SnapshotPolicy reconcile records it after each
// successful status patch (`record_verified_gauge`), and that function alone
// decides what the reconcile is entitled to claim — the mover-stamped flat
// `lastVerified`, the folded MIN for the (repository x member) grid, nothing
// when the grid regresses to unknown, and nothing new for an `Undecided` pass,
// so the last recorded value keeps AGEING (review S1).
//
// What changed is the series' LIFETIME. It used to be a sync gauge, which can
// overwrite a series but never drop one, so a deleted policy's series lingered
// with its last value until the controller restarted (the #172/#175 defect
// class) and kept firing staleness alerts for a policy that no longer existed.
// Now the recorded values sit in a map, and this callback emits only those
// whose policy object is still in the SnapshotPolicy store — and prunes the
// rest. A series exists iff its policy does AND this process's reconcile has
// recorded a value for it, which is exactly the old gauge minus the deletion
// leak. Name and labels ({namespace, name}, `name` = the SnapshotPolicy name)
// are unchanged, so dashboards and alerts keep working.
pub(super) fn register_policy_verified_timestamp(
    m: &Meter,
    stores: &ResourceStores,
    records: Arc<Mutex<VerifiedRecords>>,
) {
    let policies = stores.policies.clone();
    let _ = m
        .i64_observable_gauge("kopiur_snapshot_verified_timestamp_seconds")
        .with_description(
            "Unix timestamp of the most recent successful SnapshotPolicy verification \
             (quick or deep), from status.lastVerified.",
        )
        .with_callback(move |o| {
            // Lock BEFORE reading the store. The reflector writes a policy
            // into the store before it can trigger the reconcile that records
            // for it, so every record already in the map has its policy in a
            // store read taken after the lock, and a record written after the
            // lock waits for this prune. Reading the store first would let a
            // record land between the two and be pruned against the older
            // snapshot, hiding a live policy's series until its next reconcile.
            let mut records = lock_records(&records);
            let live = policies.state();
            for v in live_verified(&live, &mut records) {
                o.observe(v.verified_unix, &ns_name(&v.namespace, &v.name));
            }
        })
        .build();
}

/// One `SnapshotPolicy`'s most recently recorded verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::metrics) struct PolicyVerified {
    pub(in crate::metrics) namespace: String,
    pub(in crate::metrics) name: String,
    /// The value the reconcile last recorded, as unix seconds.
    pub(in crate::metrics) verified_unix: i64,
}

/// Keep the [`VerifiedRecords`] of policies still in `live` and return them;
/// drop the rest, so a deleted policy's series cannot come back and the map
/// stays bounded by the live set. A live policy with no record (never
/// verified, or not yet reconciled by this process) reports nothing. Pure
/// apart from `records`, so it is unit-tested off-OTel; output sorted by
/// (namespace, name) for deterministic tests.
pub(in crate::metrics) fn live_verified(
    live: &[Arc<SnapshotPolicy>],
    records: &mut VerifiedRecords,
) -> Vec<PolicyVerified> {
    let live: HashSet<PolicyKey> = live.iter().map(|p| policy_key(p)).collect();
    records.retain(|key, _| live.contains(key));
    let mut out: Vec<PolicyVerified> = records
        .iter()
        .map(|((namespace, name, _), ts)| PolicyVerified {
            namespace: namespace.clone(),
            name: name.clone(),
            verified_unix: *ts,
        })
        .collect();
    out.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    out
}
