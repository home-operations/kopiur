//! Per-`SnapshotPolicy` observable gauges (latest backup, backup health,
//! consecutive failures, live population) and the pure store reductions
//! behind them.

use std::sync::Arc;

use kube::ResourceExt;
use opentelemetry::KeyValue;
use opentelemetry::metrics::Meter;

use kopiur_api::{Snapshot, SnapshotPhase, SnapshotStats};

use super::ResourceStores;

// Per-policy "latest successful backup" family: answers "latest per policy",
// which the per-CR series cannot in PromQL (`max by` returns the max value,
// not the newest run — issue #172). Each metric reflects the Succeeded
// Snapshot with the greatest endTime per (namespace, policy).
pub(super) fn register_policy_last_backup_timestamp(m: &Meter, stores: &ResourceStores) {
    let snapshots = stores.snapshots.clone();
    let _ = m
        .i64_observable_gauge("kopiur_policy_last_backup_success_timestamp_seconds")
        .with_description(
            "endTime (unix seconds) of the latest Succeeded Snapshot per (namespace, policy).",
        )
        .with_callback(move |o| {
            for p in latest_per_policy(&snapshots.state()) {
                o.observe(p.end_unix, &policy_attrs(&p));
            }
        })
        .build();
}

pub(super) fn register_policy_last_backup_duration(m: &Meter, stores: &ResourceStores) {
    let snapshots = stores.snapshots.clone();
    let _ = m
        .i64_observable_gauge("kopiur_policy_last_backup_duration_seconds")
        .with_description(
            "Duration in seconds of the latest Succeeded Snapshot per (namespace, policy).",
        )
        .with_callback(move |o| {
            for p in latest_per_policy(&snapshots.state()) {
                if let Some(v) = p.duration_seconds {
                    o.observe(v, &policy_attrs(&p));
                }
            }
        })
        .build();
}

pub(super) fn register_policy_last_backup_size(m: &Meter, stores: &ResourceStores) {
    let snapshots = stores.snapshots.clone();
    let _ = m
        .i64_observable_gauge("kopiur_policy_last_backup_size_bytes")
        .with_description(
            "Logical size in bytes of the latest Succeeded Snapshot per (namespace, policy).",
        )
        .with_callback(move |o| {
            for p in latest_per_policy(&snapshots.state()) {
                if let Some(v) = p.size_bytes {
                    o.observe(v, &policy_attrs(&p));
                }
            }
        })
        .build();
}

pub(super) fn register_policy_last_backup_files(m: &Meter, stores: &ResourceStores) {
    let snapshots = stores.snapshots.clone();
    let _ = m
        .i64_observable_gauge("kopiur_policy_last_backup_files")
        .with_description(
            "File count of the latest Succeeded Snapshot per (namespace, policy), only \
             when the count is known.",
        )
        .with_callback(move |o| {
            for p in latest_per_policy(&snapshots.state()) {
                if let Some(v) = p.files {
                    o.observe(v, &policy_attrs(&p));
                }
            }
        })
        .build();
}

// Per-policy backup HEALTH (issue #196): 1 when a policy's latest terminal
// backup succeeded, 0 when it failed. `count(... == 1)` answers "how many of
// my N policies are currently healthy" — a per-policy STATE the durable
// `kopiur_snapshots_completed_total` run-counter cannot, since summing it over
// a window counts every run (23 policies × N runs), not the 23 the user
// expects for a healthy fleet. Store-backed, so a deleted policy's series
// disappears on the next collection with no explicit cleanup.
pub(super) fn register_policy_backup_health(m: &Meter, stores: &ResourceStores) {
    let snapshots = stores.snapshots.clone();
    let _ = m
        .i64_observable_gauge("kopiur_snapshotpolicy_last_backup_success")
        .with_description(
            "1 if a policy's latest finished backup succeeded, 0 if it failed, per \
             (namespace, policy). Absent until a backup finishes.",
        )
        .with_callback(move |o| {
            for h in policy_backup_health(&snapshots.state()) {
                let mut attrs = vec![
                    KeyValue::new("namespace", h.namespace.clone()),
                    KeyValue::new("policy", h.policy.clone()),
                ];
                // Per-repo health for multi-repo fan-out rows (#368,
                // audit M3); legacy rows keep the exact two-label set.
                if let Some(repo) = &h.repository {
                    attrs.push(KeyValue::new("repository", repo.clone()));
                }
                o.observe(i64::from(h.healthy), &attrs);
            }
        })
        .build();
}

// Per-policy consecutive-failure streak + live-CR count (M6, #345). These
// were sync gauges written from the SnapshotPolicy reconcile, which left a
// deleted policy's series behind forever (the #172/#175 defect class) and
// froze the streak whenever the reconcile stopped running. Store-backed,
// they are re-derived from the Snapshot store each collection: a series
// exists iff the policy currently has >= 1 Snapshot CR carrying its
// `spec.policyRef` (the same policy attribution as `kopiur_resource_phase`),
// and it vanishes with the last CR. Labels stay {namespace, name} with
// `name` = the SnapshotPolicy name, for series continuity with the old
// sync gauges.
pub(super) fn register_policy_consecutive_failures(m: &Meter, stores: &ResourceStores) {
    let snapshots = stores.snapshots.clone();
    let _ = m
        .i64_observable_gauge("kopiur_snapshot_consecutive_failures")
        .with_description(
            "Failed backups since the latest Succeeded one, per SnapshotPolicy \
             (namespace, name). Absent while the policy has no Snapshot CRs.",
        )
        .with_callback(move |o| {
            for p in policy_snapshot_counts(&snapshots.state()) {
                o.observe(p.consecutive_failures, &policy_population_attrs(&p));
            }
        })
        .build();
}

pub(super) fn register_policy_snapshots_live(m: &Meter, stores: &ResourceStores) {
    let snapshots = stores.snapshots.clone();
    let _ = m
        .i64_observable_gauge("kopiur_snapshots_live")
        .with_description(
            "Snapshot CRs per SnapshotPolicy (namespace, name). A policy without \
             `spec.retention` never prunes, so this keeps growing.",
        )
        .with_callback(move |o| {
            for p in policy_snapshot_counts(&snapshots.state()) {
                o.observe(p.live, &policy_population_attrs(&p));
            }
        })
        .build();
}

/// Attributes for the store-backed per-policy population gauges
/// (`kopiur_snapshots_live` / `kopiur_snapshot_consecutive_failures`):
/// `namespace`/`name` for series continuity with the old sync gauges, plus
/// `repository` only for a repo-pinned (multi-repo) group.
pub(in crate::metrics) fn policy_population_attrs(p: &PolicySnapshots) -> Vec<KeyValue> {
    let mut attrs = vec![
        KeyValue::new("namespace", p.namespace.clone()),
        KeyValue::new("name", p.policy.clone()),
    ];
    if let Some(repo) = &p.repository {
        attrs.push(KeyValue::new("repository", repo.clone()));
    }
    attrs
}

/// The mint-time repository pin of a Snapshot, as the normalized repo key —
/// the per-repo metrics dimension (#368). `Some` ONLY when the row carries a
/// `spec.repository` pin, which only multi-repo fan-out children (and
/// replication copies, which have no `policyRef` and never reach the policy
/// families) do — so every legacy row yields `None` and its series keep their
/// exact pre-feature label sets.
fn snapshot_repo_pin(s: &Snapshot) -> Option<String> {
    s.spec
        .repository
        .as_ref()
        .map(|pin| kopiur_api::common::repo_key(pin, &s.namespace().unwrap_or_default()))
}

/// Attributes for a per-policy "latest" series: `namespace`, `policy`, and —
/// only for a repo-pinned (multi-repo) group — `repository`. A `Vec` rather
/// than the old fixed `[KeyValue; 2]` (audit M4) so the optional dimension
/// can exist at all; unpinned groups emit exactly the legacy two-label set.
pub(in crate::metrics) fn policy_attrs(p: &PolicyLatest) -> Vec<KeyValue> {
    let mut attrs = vec![
        KeyValue::new("namespace", p.namespace.clone()),
        KeyValue::new("policy", p.policy.clone()),
    ];
    if let Some(repo) = &p.repository {
        attrs.push(KeyValue::new("repository", repo.clone()));
    }
    attrs
}

/// The latest successful backup for one (namespace, policy[, repository])
/// group. `repository` is the mint-time spec pin ([`snapshot_repo_pin`]):
/// `Some` only for a multi-repo fan-out group, `None` for every legacy row —
/// which is what keeps single-repo series byte-identical while a multi-repo
/// policy reports the latest backup PER REPOSITORY (interleaved per-repo runs
/// would otherwise make one flat "latest" flap between repos, audit M3).
#[derive(Debug, Clone, PartialEq)]
pub(in crate::metrics) struct PolicyLatest {
    pub(in crate::metrics) namespace: String,
    pub(in crate::metrics) policy: String,
    pub(in crate::metrics) repository: Option<String>,
    /// `status.timing.endTime` (unix seconds) of the winning Snapshot.
    pub(in crate::metrics) end_unix: i64,
    pub(in crate::metrics) duration_seconds: Option<i64>,
    pub(in crate::metrics) size_bytes: Option<i64>,
    pub(in crate::metrics) files: Option<i64>,
}

/// Reduce a Snapshot set to, per (namespace, policy), the **Succeeded** Snapshot
/// with the greatest `status.timing.endTime`. Snapshots without a `policyRef`,
/// without a Succeeded phase, or without a parseable `endTime` never participate.
/// Pure so "latest per policy" (unanswerable in PromQL, issue #172) is unit-tested
/// off-cluster. Output is sorted by (namespace, policy) for deterministic tests.
pub(in crate::metrics) fn latest_per_policy(snapshots: &[Arc<Snapshot>]) -> Vec<PolicyLatest> {
    use std::collections::HashMap;
    let mut best: HashMap<(String, String, Option<String>), PolicyLatest> = HashMap::new();
    for s in snapshots {
        let Some(policy) = s.spec.policy_ref.as_ref().map(|p| p.name.clone()) else {
            continue;
        };
        let Some(status) = s.status.as_ref() else {
            continue;
        };
        // Succeeded ONLY, unlike `snapshot_success_unix` above — and the
        // difference is deliberate. These gauges report the size, duration and
        // file count of a snapshot; an `Unchanged` run has none of those,
        // because it produced no manifest. Letting it win "latest" would blank
        // out the size/duration/file series for a policy whose data simply
        // stopped changing. The last snapshot that actually exists stays the
        // one described here; liveness is the other function's job.
        let describes_a_manifest = status.phase.as_ref().is_some_and(|p| match p {
            SnapshotPhase::Succeeded => true,
            SnapshotPhase::Unchanged
            | SnapshotPhase::Pending
            | SnapshotPhase::Running
            | SnapshotPhase::Failed
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered => false,
            // An uninterpretable phase describes nothing; leave the last real
            // snapshot as the one these size/duration/file series report.
            SnapshotPhase::Unknown(_) => false,
        });
        if !describes_a_manifest {
            continue;
        }
        let Some(end_unix) = status
            .timing
            .as_ref()
            .and_then(|t| t.end_time.as_deref())
            .and_then(kopiur_api::common::rfc3339_unix_secs)
        else {
            continue;
        };
        let namespace = s.namespace().unwrap_or_default();
        let repository = snapshot_repo_pin(s);
        let candidate = PolicyLatest {
            namespace: namespace.clone(),
            policy: policy.clone(),
            repository: repository.clone(),
            end_unix,
            duration_seconds: status.timing.as_ref().and_then(|t| t.duration_seconds),
            size_bytes: status.stats.as_ref().and_then(|st| st.size_bytes),
            files: status.stats.as_ref().and_then(SnapshotStats::total_files),
        };
        best.entry((namespace, policy, repository))
            .and_modify(|cur| {
                if candidate.end_unix > cur.end_unix {
                    *cur = candidate.clone();
                }
            })
            .or_insert(candidate);
    }
    let mut out: Vec<PolicyLatest> = best.into_values().collect();
    out.sort_by(|a, b| {
        (a.namespace.as_str(), a.policy.as_str(), &a.repository).cmp(&(
            b.namespace.as_str(),
            b.policy.as_str(),
            &b.repository,
        ))
    });
    out
}

/// Whether a policy's most recent *completed* backup succeeded (issue #196).
#[derive(Debug, Clone, PartialEq)]
pub(in crate::metrics) struct PolicyHealth {
    pub(in crate::metrics) namespace: String,
    pub(in crate::metrics) policy: String,
    /// The mint-time spec pin ([`snapshot_repo_pin`]): per-repo health for a
    /// multi-repo fan-out (audit M3 — interleaved per-repo results would
    /// otherwise flap one flat health bit, so a permanently-failing repo B
    /// among repo A successes could never alert). `None` for legacy rows.
    pub(in crate::metrics) repository: Option<String>,
    /// `true` when the latest terminal (Succeeded/Failed) Snapshot for this policy
    /// is Succeeded.
    pub(in crate::metrics) healthy: bool,
}

/// Reduce a Snapshot set to, per (namespace, policy), whether that policy's LATEST
/// terminal backup succeeded — the signal behind `kopiur_snapshotpolicy_last_backup_success`.
///
/// This answers "of my N policies, how many currently have a healthy last backup"
/// (issue #196) — the question the durable `kopiur_snapshots_completed_total`
/// counter can't, because summing it over a window counts every *run*, not the
/// per-policy *state* (23 policies × N runs ≫ 23). "Latest" is by
/// `metadata.creationTimestamp` (always present, monotonic with attempt order), so
/// a policy whose newest attempt FAILED reports `0` even though an older run
/// succeeded. Only terminal (`Succeeded`/`Failed`) Snapshots carrying a `policyRef`
/// participate — an in-flight `Running`/`Pending` run never flips the state, and
/// `Discovered` snapshots (no `policyRef`) are excluded. A policy with no terminal
/// backup yet is simply absent (genuinely "unknown", not healthy or failed). Pure so
/// the reduction is unit-tested off-cluster; output sorted for deterministic tests.
pub(in crate::metrics) fn policy_backup_health(snapshots: &[Arc<Snapshot>]) -> Vec<PolicyHealth> {
    use std::collections::HashMap;
    // (ns, policy, repo pin) -> (creation_unix of the winning terminal
    // snapshot, healthy). The pin dimension keeps each repository's health
    // independent (audit M3); legacy unpinned rows all share the `None` group.
    let mut best: HashMap<(String, String, Option<String>), (i64, bool)> = HashMap::new();
    for s in snapshots {
        let Some(policy) = s.spec.policy_ref.as_ref().map(|p| p.name.clone()) else {
            continue;
        };
        let healthy = match s.status.as_ref().and_then(|st| st.phase.as_ref()) {
            // `Unchanged` is a healthy terminal outcome. Skipping it (the old
            // `_ => continue`) would leave the LAST FAILED run as the winning
            // observation forever, pinning the policy unhealthy and making
            // `KopiurSnapshotFailed`'s recovery gate unable to ever clear.
            Some(SnapshotPhase::Succeeded | SnapshotPhase::Unchanged) => true,
            Some(SnapshotPhase::Failed) => false,
            // Non-terminal / Discovered / Deleting never define "last backup"
            // (spelled out rather than `_ =>` so a new phase must be classified
            // here before it can compile).
            Some(
                SnapshotPhase::Pending
                | SnapshotPhase::Running
                | SnapshotPhase::Deleting
                | SnapshotPhase::Discovered,
            )
            | None => continue,
            // An uninterpretable phase is neither healthy nor failed — leave the
            // policy's last *known* terminal observation standing rather than
            // guessing, in either direction.
            Some(SnapshotPhase::Unknown(_)) => continue,
        };
        let created = s
            .metadata
            .creation_timestamp
            .as_ref()
            .map(|t| t.0.as_second())
            .unwrap_or(0);
        let namespace = s.namespace().unwrap_or_default();
        best.entry((namespace, policy, snapshot_repo_pin(s)))
            .and_modify(|cur| {
                if created >= cur.0 {
                    *cur = (created, healthy);
                }
            })
            .or_insert((created, healthy));
    }
    let mut out: Vec<PolicyHealth> = best
        .into_iter()
        .map(
            |((namespace, policy, repository), (_, healthy))| PolicyHealth {
                namespace,
                policy,
                repository,
                healthy,
            },
        )
        .collect();
    out.sort_by(|a, b| {
        (a.namespace.as_str(), a.policy.as_str(), &a.repository).cmp(&(
            b.namespace.as_str(),
            b.policy.as_str(),
            &b.repository,
        ))
    });
    out
}

/// Per-(namespace, policy) Snapshot population figures for the store-backed
/// `kopiur_snapshots_live` / `kopiur_snapshot_consecutive_failures` gauges.
#[derive(Debug, Clone, PartialEq)]
pub(in crate::metrics) struct PolicySnapshots {
    pub(in crate::metrics) namespace: String,
    pub(in crate::metrics) policy: String,
    /// The mint-time spec pin ([`snapshot_repo_pin`]): per-repo streaks for a
    /// multi-repo fan-out (audit M3 — with one flat group, repo A's
    /// interleaved successes RESET the streak repo B's failures were building,
    /// so a permanently-failing repo B never crossed the `>= 3` alert). `None`
    /// for legacy rows, whose flat group is unchanged.
    pub(in crate::metrics) repository: Option<String>,
    /// Snapshot CRs currently carrying this policy's `spec.policyRef`.
    pub(in crate::metrics) live: i64,
    /// Trailing Failed streak before the latest Succeeded terminal backup
    /// ([`crate::snapshot_policy::consecutive_failures`]).
    pub(in crate::metrics) consecutive_failures: i64,
}

/// Group a Snapshot set per (namespace, policy) — the same `spec.policyRef`
/// attribution as `kopiur_resource_phase` (Snapshots without a `policyRef` never
/// participate) — and reduce each group to its live count + consecutive-failure
/// streak. Pure so the store-derivation is unit-tested off-OTel; output sorted
/// for deterministic tests.
pub(in crate::metrics) fn policy_snapshot_counts(
    snapshots: &[Arc<Snapshot>],
) -> Vec<PolicySnapshots> {
    use std::collections::HashMap;
    let mut groups: HashMap<(String, String, Option<String>), Vec<&Snapshot>> = HashMap::new();
    for s in snapshots {
        let Some(policy) = s.spec.policy_ref.as_ref().map(|p| p.name.clone()) else {
            continue;
        };
        groups
            .entry((
                s.namespace().unwrap_or_default(),
                policy,
                snapshot_repo_pin(s),
            ))
            .or_default()
            .push(s.as_ref());
    }
    let mut out: Vec<PolicySnapshots> = groups
        .into_iter()
        .map(|((namespace, policy, repository), group)| PolicySnapshots {
            namespace,
            policy,
            repository,
            live: group.len() as i64,
            consecutive_failures: crate::snapshot_policy::consecutive_failures(
                group.iter().copied(),
            ),
        })
        .collect();
    out.sort_by(|a, b| {
        (a.namespace.as_str(), a.policy.as_str(), &a.repository).cmp(&(
            b.namespace.as_str(),
            b.policy.as_str(),
            &b.repository,
        ))
    });
    out
}
