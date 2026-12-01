//! Auto-adoption of discovered snapshots into identity-matching
//! `SnapshotPolicy`s (fixes #210).
//!
//! A `discovered` `Snapshot` row is an immortal catalog entry for a kopia
//! snapshot the operator did not produce. When such a row's kopia identity
//! EXACTLY matches a live `SnapshotPolicy`'s resolved identity, the policy
//! *adopts* it: a fresh `origin: Adopted` `Snapshot` is created in the policy's
//! namespace carrying the policy's config label, then the discovered row is
//! deleted. The adopted row is now GFS-governed like any produced backup — it
//! participates in `spec.retention` and is eventually pruned — instead of
//! sitting in the catalog forever.
//!
//! This module is the **pure decision layer** ([`adoption_candidates`],
//! [`plan_adoption`], [`build_adopted_snapshot`]); the kube LIST/create/delete
//! is the thin IO in [`crate::snapshot_policy`]. Every rule below is unit-tested
//! here.
//!
//! ## Safety invariants (each maps to a test)
//!
//! 1. **Cluster-wide LIST** (IO side): discovered candidates are LISTed via
//!    `crate::controllers::scoped_api` so a `ClusterRepository`'s rows in other
//!    namespaces are seen — a policy-namespaced LIST would silently miss them.
//! 2. **Structured-identity equality** ([`identities_match`]): username AND
//!    hostname AND `sourcePath` must all match exactly. NEVER via
//!    `identity_string` (which omits the path when `None`, while kopia rows
//!    always carry one — a false match).
//! 3. **Foreign-cluster hard refusal** ([`is_foreign_cluster`]): even on an
//!    exact identity match, a candidate whose hostname classifies
//!    [`HostClass::ForeignCluster`] under the repository's
//!    `identityDefaults.cluster` is refused (defense in depth).
//! 4. **Recreate, never relabel** (IO side): the adopted row is created FIRST,
//!    then the discovered row deleted — so a crash between the two is healed by
//!    the next wave, never losing the catalog entry.
//! 5. **No ownerReference** on adopted rows ([`build_adopted_snapshot`]) — a
//!    repository owner-ref plus `deletionPolicy: Delete` would turn `kubectl
//!    delete repository` into a GC-driven kopia-deletion wave.
//! 6. **Adoption AFTER retention** (IO side), consuming SEPARATE LISTs.
//! 7. **Batching**: at most [`POLICY_ADOPTION_BATCH`] adoptions per pass, in
//!    deterministic (snapshot-id) order.
//! 8. **Retention-aware under `Retain`/`Orphan`** ([`AdoptionRetentionGate`]):
//!    a candidate GFS would immediately prune is never adopted — the adopted
//!    CR would be deleted on the next retention pass while the kopia snapshot
//!    survives, be re-discovered by the next catalog scan, and be re-adopted:
//!    an adopt→prune→rediscover cycle that never converges and recycles the
//!    repository's discovery Job forever. Under `Delete` every candidate is
//!    adopted (the #210 drain: retention then genuinely prunes kopia data, so
//!    the pool empties).

use std::collections::{BTreeMap, BTreeSet};

use kube::ResourceExt;

use kopiur_api::common::{
    DeletionPolicy, PolicyRef, ResolvedIdentity, Retention, SnapshotAdoption,
};
use kopiur_api::retention::select_kept;
use kopiur_api::snapshot::{
    ResolvedSnapshot, SnapshotInfo, SnapshotSpec, SnapshotStats, SnapshotStatus, SnapshotTiming,
};
use kopiur_api::{
    HostClass, Origin, Snapshot, SnapshotPhase, SnapshotPolicy, classify_hostname, identity_string,
};

use crate::consts::{CONFIG_LABEL, ORIGIN_LABEL, REPOSITORY_UID_LABEL, SNAPSHOT_ID_LABEL};
use crate::snapshot_policy::SnapshotRetentionView;

/// At most this many discovered snapshots are adopted per reconcile pass. This
/// bound is what keeps the (unbatched) retention delete loop bounded per pass:
/// each pass re-LISTs and re-plans, so any remainder is picked up next pass.
pub const POLICY_ADOPTION_BATCH: usize = 50;

/// A discovered `Snapshot` row eligible for adoption, distilled to the fields the
/// planner and builder need. Extracted from a `discovered`-origin `Snapshot` CR
/// by [`adoption_candidates`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptionCandidate {
    /// Namespace the discovered row lives in (where the delete lands — may differ
    /// from the policy's namespace for a `ClusterRepository`).
    pub namespace: String,
    /// The discovered row's CR name.
    pub name: String,
    /// The kopia snapshot id this row represents (`status.snapshot.kopiaSnapshotID`).
    pub snapshot_id: String,
    /// The kopia identity recorded on the row (`status.snapshot.identity`).
    pub identity: ResolvedIdentity,
    /// The row's `status.timing`, carried onto the adopted row verbatim.
    pub timing: Option<SnapshotTiming>,
    /// The row's `status.stats`, carried onto the adopted row verbatim.
    pub stats: Option<SnapshotStats>,
    /// The row's `spec.pin`, carried onto the adopted row.
    pub pinned: bool,
    /// The row's decoded `kopiur-meta` metadata (`status.recorded`), carried
    /// onto the adopted row verbatim so adoption never drops recorded identity.
    pub recorded: Option<kopiur_api::RecordedSnapshotMeta>,
    /// The row's `status.snapshot.description`, carried onto the adopted row.
    pub description: Option<String>,
}

/// Extract adoption candidates from a `Snapshot` population: `discovered`-origin
/// rows of THIS repository (`repo_uid`) that are not terminating and carry a
/// resolvable kopia id + identity in status. Pure.
///
/// Takes borrows (`impl IntoIterator<Item = &Snapshot>`) so the reflector-store
/// path can feed it `Arc`-held rows without wholesale-cloning full objects
/// (#382 M3, C8) — only the candidate's distilled fields are cloned. The scope
/// is deliberately NOT namespace-filtered: discovered rows are matched across
/// every namespace the caller's population covers (install scope), matching
/// the live `origin=discovered,repository-uid=<uid>` LIST semantics.
///
/// SKIPs (returns nothing for):
/// - rows not labeled `origin: discovered` or not for `repo_uid`;
/// - **terminating** rows (`metadata.deletionTimestamp` set) — a row already
///   being expired must not be re-created under a new identity;
/// - rows missing `status.snapshot` (no id/identity to match on).
pub fn adoption_candidates<'a>(
    repo_uid: &str,
    rows: impl IntoIterator<Item = &'a Snapshot>,
) -> Vec<AdoptionCandidate> {
    rows.into_iter()
        .filter_map(|s| {
            let labels = s.labels();
            if labels.get(ORIGIN_LABEL).map(String::as_str)
                != Some(Origin::Discovered.label_value())
            {
                return None;
            }
            if labels.get(REPOSITORY_UID_LABEL).map(String::as_str) != Some(repo_uid) {
                return None;
            }
            // SKIP terminating rows — never re-create one that is being expired.
            if s.metadata.deletion_timestamp.is_some() {
                return None;
            }
            let status = s.status.as_ref()?;
            let info = status.snapshot.as_ref()?;
            if info.kopia_snapshot_id.is_empty() {
                return None;
            }
            Some(AdoptionCandidate {
                namespace: s.namespace().unwrap_or_default(),
                name: s.name_any(),
                snapshot_id: info.kopia_snapshot_id.clone(),
                identity: info.identity.clone(),
                timing: status.timing.clone(),
                stats: status.stats.clone(),
                pinned: s.spec.pin,
                recorded: status.recorded.clone(),
                description: info.description.clone(),
            })
        })
        .collect()
}

/// What one adoption pass decided: the rows to adopt (already filtered, sorted,
/// and capped) and whether to request an on-demand catalog scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptionPlan {
    /// Candidates to adopt this pass (≤ [`POLICY_ADOPTION_BATCH`], snapshot-id order).
    pub adopt: Vec<AdoptionCandidate>,
    /// Whether to stamp the on-demand catalog-scan request on the repository.
    pub request_scan: bool,
    /// Identity-matching, non-owned candidates deliberately left `discovered`
    /// because [`AdoptionRetentionGate`] proved GFS would immediately prune
    /// them (inv. 8). Surfaced via `status.adoption.skippedByRetention`.
    pub skipped_by_retention: u64,
    /// Discovered candidates whose identity matched this policy, counted BEFORE
    /// the own-id and retention filters — "history relevant to me exists",
    /// independent of whether this pass adopted any of it. Surfaced verbatim as
    /// `status.adoption.lastScanMatched`.
    pub identity_matched: u32,
    /// Discovered candidates in this repository's catalog that did NOT match
    /// (`candidates.len() - identity_matched`). Surfaced as
    /// `status.adoption.lastScanUnmatched`. Both counts are `0` when the
    /// catalog was empty at this pass — neutral facts, never a judgment.
    pub unmatched: u32,
}

/// What this policy already carries and has already asked for — the inputs to
/// the own-id filter and the once-per-identity scan-request arm.
pub struct AdoptionHistory<'a> {
    /// Kopia ids of the policy's existing config-labeled `Snapshot` children.
    pub own_snapshot_ids: &'a BTreeSet<String>,
    /// Whether the policy has ANY terminal-successful history.
    pub has_history: bool,
    /// `status.adoption.scanRequestedIdentity` — the identity a no-match scan
    /// was already requested for, so that arm fires once per (policy, identity).
    pub scan_requested_identity: Option<&'a str>,
}

/// The retention context [`plan_adoption`] needs to enforce invariant 8. Built
/// by `snapshot_policy::run_adoption` from the SAME pre-prune `backups` LIST
/// the retention pass just evaluated.
pub struct AdoptionRetentionGate<'a> {
    /// The policy's GFS retention (`spec.retention`). `None` = the policy never
    /// prunes, so adopting cannot loop — no gating.
    pub retention: Option<&'a Retention>,
    /// The `deletionPolicy` adopted rows will carry — resolve it with
    /// [`effective_deletion_policy`] so this gate and [`build_adopted_snapshot`]
    /// can never disagree on which convergence regime applies.
    pub deletion_policy: DeletionPolicy,
    /// Retention views of the policy's current config-labeled children.
    pub own_views: &'a [SnapshotRetentionView],
    /// The policy CR name — candidate views take the FUTURE adopted CR name
    /// ([`adopted_cr_name`]) as their retention id, so `select_kept`'s
    /// equal-`end_time` tie-break resolves identically at gate time and on the
    /// next retention pass.
    pub policy_name: &'a str,
}

/// Decide the adoption plan for one pass. **Pure** — exhaustive over
/// [`SnapshotAdoption`], no `_ =>`.
///
/// - [`SnapshotAdoption::Ignore`] → adopt nothing, request no scan.
/// - [`SnapshotAdoption::Adopt`] → adopt every candidate that (inv. 2) matches
///   the policy's live-resolved identity structurally AND (inv. 3) is not a
///   foreign-cluster hostname AND is not already carried by a config-label
///   `Snapshot` (`own_snapshot_ids`) AND (inv. 8) would survive the policy's
///   retention under an effective `Retain`/`Orphan` deletion policy (`gate`);
///   sorted by snapshot id and capped at [`POLICY_ADOPTION_BATCH`] (inv. 7).
///
/// `request_scan` is true when this pass adopted anything (a wave implies more
/// may exist behind the catalog's `retain` caps), OR — for a brand-new /
/// delete-then-recreated policy — when NO candidate matched at all, the policy
/// has no history yet, and no scan was already requested for THIS identity
/// (`scan_requested_identity`). That last arm fires exactly once per (policy,
/// identity): a scan that yields nothing stays quiet forever after. A wave
/// whose every candidate was withheld by the retention gate requests NO scan
/// (`adopt` is empty, and gated candidates count as `matched_any`) — this is
/// what lets the pathological adopt→prune→rediscover cycle terminate.
pub fn plan_adoption(
    mode: SnapshotAdoption,
    policy_identity: &ResolvedIdentity,
    repo_cluster: Option<&str>,
    candidates: Vec<AdoptionCandidate>,
    history: &AdoptionHistory<'_>,
    gate: &AdoptionRetentionGate<'_>,
) -> AdoptionPlan {
    match mode {
        SnapshotAdoption::Ignore => AdoptionPlan {
            adopt: Vec::new(),
            request_scan: false,
            skipped_by_retention: 0,
            // An opted-out policy runs no scan pass, so it observes nothing.
            identity_matched: 0,
            unmatched: 0,
        },
        SnapshotAdoption::Adopt => {
            // Identity-matching, non-foreign candidates (inv. 2 + 3). `matched_any`
            // is computed BEFORE the own-id filter: a candidate that matched but is
            // already ours means there IS relevant history, so it must not trigger a
            // "nothing matched" scan request. The retention gate (inv. 8) runs after
            // BOTH — a retention-withheld candidate is still "history exists".
            let seen = candidates.len();
            let mut matched: Vec<AdoptionCandidate> = candidates
                .into_iter()
                .filter(|c| {
                    identities_match(policy_identity, &c.identity)
                        && !is_foreign_cluster(&c.identity.hostname, repo_cluster)
                })
                .collect();
            let matched_any = !matched.is_empty();
            // Scan-outcome counts, pinned here — before the own-id and retention
            // filters consume `matched` — so they report what the catalog HELD,
            // not what this pass happened to adopt.
            let identity_matched = u32::try_from(matched.len()).unwrap_or(u32::MAX);
            let unmatched = u32::try_from(seen - matched.len()).unwrap_or(u32::MAX);
            matched.retain(|c| !history.own_snapshot_ids.contains(&c.snapshot_id));
            let skipped_by_retention = apply_retention_gate(&mut matched, gate);
            // Deterministic order (inv. 7) so a capped pass always adopts the same
            // prefix, and the batch cap.
            matched.sort_by(|a, b| a.snapshot_id.cmp(&b.snapshot_id));
            matched.truncate(POLICY_ADOPTION_BATCH);
            let adopt = matched;

            let already_requested =
                history.scan_requested_identity == Some(identity_string(policy_identity).as_str());
            let no_match_first_time = !matched_any && !history.has_history && !already_requested;
            let request_scan = !adopt.is_empty() || no_match_first_time;
            AdoptionPlan {
                adopt,
                request_scan,
                skipped_by_retention,
                identity_matched,
                unmatched,
            }
        }
    }
}

/// Invariant 8: withhold every candidate GFS would immediately prune when the
/// adopted row's `deletionPolicy` would be `Retain`/`Orphan` (a CR-only prune —
/// the kopia snapshot survives, re-discovers, and re-adopts forever). Under
/// `Delete` the adopt-then-prune cycle performs real kopia deletion and
/// converges, so nothing is withheld. Exhaustive over [`DeletionPolicy`].
/// Returns how many candidates were withheld.
///
/// The gate evaluates `select_kept` over own views ∪ candidate views. This
/// pre-prune evaluation is stable across passes because (a) `select_kept` is
/// time-invariant (buckets derive purely from end times — no `now`), (b)
/// removing a non-kept row never changes any other row's bucket outcome, and
/// (c) equal-`end_time` ties break by id, and candidate views use the future
/// adopted CR name — so the gate and the next retention pass resolve ties
/// identically.
fn apply_retention_gate(
    matched: &mut Vec<AdoptionCandidate>,
    gate: &AdoptionRetentionGate<'_>,
) -> u64 {
    let retention = match gate.deletion_policy {
        DeletionPolicy::Delete => return 0,
        DeletionPolicy::Retain | DeletionPolicy::Orphan => match gate.retention {
            None => return 0,
            Some(r) => r,
        },
    };
    let before = matched.len();
    let mut views: Vec<SnapshotRetentionView> = gate.own_views.to_vec();
    views.extend(
        matched
            .iter()
            .filter_map(|c| candidate_view(gate.policy_name, c)),
    );
    let kept: BTreeSet<String> = select_kept(&views, retention).keep.into_iter().collect();
    matched.retain(|c| kept.contains(&adopted_cr_name(gate.policy_name, &c.snapshot_id)));
    (before - matched.len()) as u64
}

/// The retention view the adopted CR for `candidate` WOULD have: id = the
/// future adopted CR name, end time from the discovered row's timing, pin
/// carried. A candidate with no parseable end time yields `None` and is thus
/// withheld by the gate — its kept-ness is unprovable, so it stays a truthful
/// discovered row. (Defensive: the catalog always writes timing on discovered
/// rows.)
fn candidate_view(
    policy_name: &str,
    candidate: &AdoptionCandidate,
) -> Option<SnapshotRetentionView> {
    let end = candidate.timing.as_ref()?.end_time.as_deref()?;
    let end_time = chrono::DateTime::parse_from_rfc3339(end)
        .ok()?
        .with_timezone(&chrono::Utc);
    Some(SnapshotRetentionView {
        name: adopted_cr_name(policy_name, &candidate.snapshot_id),
        end_time,
        pinned: candidate.pinned,
    })
}

/// Structured identity equality (inv. 2): username AND hostname AND `sourcePath`
/// all equal. Deliberately field-by-field, NOT [`identity_string`] — the string
/// form drops the path when it is `None`, so `alice@host` would spuriously match
/// `alice@host:/data` (kopia rows always carry a path).
fn identities_match(policy: &ResolvedIdentity, candidate: &ResolvedIdentity) -> bool {
    policy.username == candidate.username
        && policy.hostname == candidate.hostname
        && policy.source_path == candidate.source_path
}

/// Whether a hostname is another cluster's under this repository's
/// `identityDefaults.cluster` (inv. 3). Only [`HostClass::ForeignCluster`]
/// refuses; `Bare`/`OwnCluster` do not.
fn is_foreign_cluster(hostname: &str, cluster: Option<&str>) -> bool {
    matches!(
        classify_hostname(hostname, cluster),
        HostClass::ForeignCluster { .. }
    )
}

/// Build the adopted `Snapshot` (spec + metadata) and its `status` for a
/// candidate, in the `policy`'s namespace. **Pure.** The status is returned
/// separately so the caller creates the CR then PATCHes the status subresource.
///
/// - **Name**: `<policy>-adopted-<first16(snapshot_id)>-<hash8(snapshot_id)>`,
///   length-capped by [`crate::naming::capped_name`]. The first-16 prefix is
///   kept for human correlation with the kopia id; the trailing
///   [`crate::naming::short_hash`] of the FULL id makes the name
///   collision-free even when two ids in the same policy share a ≥16-char
///   prefix (two ids differing only after char 16 previously minted the SAME
///   name — see the `adopted_row_matches_candidate` name-collision guard in
///   `snapshot_policy.rs`, which this fix makes unreachable for that case).
/// - **Labels**: mirror the discovered-row set — `origin: adopted`,
///   `SNAPSHOT_ID_LABEL`, `REPOSITORY_UID_LABEL` — plus `CONFIG_LABEL` (the
///   policy name) so retention governs it.
/// - **Spec**: `policyRef` = the policy; `deletionPolicy` =
///   `spec.defaultDeletionPolicy` (else `Delete`); `pin` carried from the
///   candidate; NO `onScheduleDelete`.
/// - **Meta**: NO ownerReferences (inv. 5).
/// - **Status**: `phase: Succeeded`, `origin: Adopted`, the kopia id + identity,
///   timing + stats verbatim, and `resolved.repository` pinned via
///   [`crate::snapshot::pinned_repository_ref`] — the pin that makes deletion,
///   batching, and `produced_ids_for` attribute the row to its repository.
pub fn build_adopted_snapshot(
    policy: &SnapshotPolicy,
    repo_uid: &str,
    candidate: &AdoptionCandidate,
    repo_ref: &kopiur_api::common::RepositoryRef,
) -> (Snapshot, SnapshotStatus) {
    let policy_name = policy.name_any();
    let namespace = policy.namespace().unwrap_or_default();
    let cr_name = adopted_cr_name(&policy_name, &candidate.snapshot_id);

    let mut labels = BTreeMap::new();
    labels.insert(
        ORIGIN_LABEL.to_string(),
        Origin::Adopted.label_value().to_string(),
    );
    labels.insert(CONFIG_LABEL.to_string(), policy_name.clone());
    labels.insert(SNAPSHOT_ID_LABEL.to_string(), candidate.snapshot_id.clone());
    labels.insert(REPOSITORY_UID_LABEL.to_string(), repo_uid.to_string());

    let deletion_policy = effective_deletion_policy(policy);

    // `repo_ref` is threaded by the caller (pure fn, no error path here): the
    // repository the row was DISCOVERED in. Normalized once and used for both
    // pins below.
    let pinned_repo = crate::snapshot::pinned_repository_ref(repo_ref, &namespace);
    // The mint-time spec pin (#368): stamped only when the policy is
    // multi-repo — the retention buckets key on it, and the row must land in
    // the bucket of the repository it actually lives in. Single-repo adopted
    // rows stay unpinned, byte-identical to the pre-multi-repo wire.
    let spec_pin = kopiur_api::is_multi_repo(&policy.spec).then(|| pinned_repo.clone());

    let mut snapshot = Snapshot::new(
        &cr_name,
        SnapshotSpec {
            repository: spec_pin,
            source: None,
            policy_ref: Some(PolicyRef {
                name: policy_name.clone(),
                namespace: None,
            }),
            tags: None,
            failure_policy: None,
            deletion_policy: Some(deletion_policy),
            // Adopted rows have no owning schedule.
            on_schedule_delete: None,
            pin: candidate.pinned,
            mover: None,
            description: None,
        },
    );
    // NO ownerReferences (inv. 5).
    snapshot.metadata = crate::io::child_meta(&cr_name, &namespace, labels, None);

    let status = SnapshotStatus {
        phase: Some(SnapshotPhase::Succeeded),
        origin: Some(Origin::Adopted),
        snapshot: Some(SnapshotInfo {
            kopia_snapshot_id: candidate.snapshot_id.clone(),
            identity: candidate.identity.clone(),
            description: candidate.description.clone(),
        }),
        timing: candidate.timing.clone(),
        stats: candidate.stats.clone(),
        recorded: candidate.recorded.clone(),
        resolved: Some(ResolvedSnapshot {
            repository: Some(pinned_repo),
            sources: Vec::new(),
            // Pin the recipe's projection opt-in like a produced row, so the
            // deletion path re-projects credentials correctly (never reads the
            // adopted row as "predates the pin").
            credential_projection: Some(crate::snapshot::projection_to_pin(policy)),
            // No mover ran for an adopted row, so no cache budgets were resolved.
            cache: None,
        }),
        ..Default::default()
    };

    (snapshot, status)
}

/// The name the adopted `Snapshot` CR for `snapshot_id` gets:
/// `<policy>-adopted-<first16(id)>-<hash8(full id)>`, length-capped. The
/// first-16 prefix keeps human correlation with the kopia id; the trailing
/// hash of the FULL id keeps names distinct for ids sharing a ≥16-char prefix.
/// Shared by [`build_adopted_snapshot`] and the retention gate's candidate
/// views (inv. 8 tie-break determinism) — keep them on this one helper.
pub fn adopted_cr_name(policy_name: &str, snapshot_id: &str) -> String {
    let short: String = snapshot_id.chars().take(16).collect();
    let hash = crate::naming::short_hash(snapshot_id);
    crate::naming::capped_name(&format!("{policy_name}-adopted-{short}-{hash}"))
}

/// The `deletionPolicy` an adopted row will carry: the policy's
/// `spec.defaultDeletionPolicy`, else `Delete`. One resolver shared by
/// [`build_adopted_snapshot`] and [`AdoptionRetentionGate::deletion_policy`]
/// so the builder and the gate can never disagree on which convergence regime
/// (inv. 8) applies.
pub fn effective_deletion_policy(policy: &SnapshotPolicy) -> DeletionPolicy {
    policy
        .spec
        .default_deletion_policy
        .unwrap_or(DeletionPolicy::Delete)
}

/// The `AdoptionSkippedByRetention` Normal-Event note (inv. 8). **Pure** so the
/// required contents are unit-asserted: the count, the identity, why the rows
/// stay discovered, and every lever that changes the outcome.
pub fn adoption_skipped_event_message(count: u64, identity: &str) -> String {
    format!(
        "Did not adopt {count} discovered snapshot(s) matching identity {identity}: \
         spec.retention would prune them at once, and under deletionPolicy Retain/Orphan \
         they would be re-discovered and re-adopted in a loop. They stay discovered. To \
         adopt them: widen spec.retention, set spec.defaultDeletionPolicy: Delete, or pin \
         one with spec.pin. To stop adoption: set spec.adoption: Ignore."
    )
}

/// The `SnapshotsAdopted` Normal-Event note. **Pure** so the required contents
/// are unit-asserted: the count, the identity, that the rows are now GFS-governed
/// and WILL be pruned per `spec.retention`, and BOTH opt-outs.
pub fn adoption_event_message(count: u64, identity: &str) -> String {
    format!(
        "Adopted {count} discovered snapshot(s) matching identity {identity}. They now \
         follow spec.retention and will be pruned like this policy's own snapshots. To opt \
         out, set spec.adoption: Ignore on this SnapshotPolicy or spec.catalog.adoption: \
         Ignore on the repository."
    )
}

#[cfg(test)]
mod tests;
