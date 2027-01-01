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
//! 2. **Structured-identity equality** ([`PolicyIdentity::owns`]): username AND
//!    hostname AND `sourcePath`, as kopia RECORDED them, must all match exactly.
//!    NEVER via `identity_string` (which omits the path when `None`, while kopia
//!    rows always carry one — a false match).
//! 3. **Foreign-cluster hard refusal** ([`is_foreign_cluster`]): even on an
//!    exact identity match, a policy whose own hostname classifies
//!    [`HostClass::ForeignCluster`] under the repository's
//!    `identityDefaults.cluster` adopts nothing (defense in depth). The recorded
//!    hostname may be a kopia server login's, which names no cluster.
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

use std::collections::BTreeSet;

use kube::ResourceExt;

use kopiur_api::common::{
    CatalogBounds, DeletionPolicy, RepositoryMode, ResolvedIdentity, Retention, SnapshotAdoption,
    effective_adoption,
};
use kopiur_api::identity::{RecordedIdentity, SourcePath};
use kopiur_api::repository::{OtherWriters, RepositoryRoute};
use kopiur_api::retention::select_kept;
use kopiur_api::snapshot::{SnapshotStats, SnapshotTiming};
use kopiur_api::{HostClass, Origin, Snapshot, classify_hostname, identity_string};

use crate::consts::{ORIGIN_LABEL, REPOSITORY_UID_LABEL};
use crate::server_access::KopiaWrites;
use crate::snapshot_policy::SnapshotRetentionView;

mod build;

pub use build::{adopted_cr_name, build_adopted_snapshot, effective_deletion_policy};

/// Whether a policy adopts from the repository `route` reaches: its own setting, the
/// repository's, or the default for a repository others may write to as well
/// ([`effective_adoption`]).
///
/// Never from a read-only repository behind a kopia server. Retention governs an adopted
/// snapshot and would ask for its deletion, which Kopiur has to refuse there
/// ([`KopiaWrites`]), so the adopted object could never go.
pub fn adoption_in(
    policy: Option<SnapshotAdoption>,
    catalog: Option<&CatalogBounds>,
    route: &RepositoryRoute,
    mode: RepositoryMode,
) -> SnapshotAdoption {
    match KopiaWrites::in_repository(route, mode) {
        KopiaWrites::RefusedHere => SnapshotAdoption::Ignore,
        KopiaWrites::UpToKopia => {
            effective_adoption(policy, catalog, OtherWriters::for_route(route))
        }
    }
}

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

/// The identity one policy adopts under, in one repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyIdentity {
    /// The hostname the policy goes by, where the cluster suffix is.
    hostname: String,
    /// What kopia records its snapshots under. `None` for a policy with no path
    /// of its own (a `pvcSelector`), which matches no row.
    recorded: Option<RecordedIdentity>,
    /// How status and events name it: the recorded identity, or else the
    /// policy's.
    label: String,
}

impl PolicyIdentity {
    /// The policy that calls itself `id`, in the repository `route` reaches.
    pub fn new(
        route: &RepositoryRoute,
        id: &ResolvedIdentity,
    ) -> Result<Self, kopiur_api::ValidationError> {
        let recorded = match &id.source_path {
            Some(path) => {
                let path = SourcePath::parse(path)?;
                Some(RecordedIdentity::for_route(route, id, &path)?)
            }
            None => None,
        };
        Ok(Self {
            hostname: id.hostname.clone(),
            label: recorded
                .as_ref()
                .map_or_else(|| identity_string(id), ToString::to_string),
            recorded,
        })
    }

    /// How status and events name this identity.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Structured identity equality (inv. 2): username AND hostname AND
    /// `sourcePath` all equal. Deliberately NOT over [`identity_string`] — the
    /// string form drops the path when it is `None`, so `alice@host` would
    /// spuriously match `alice@host:/data` (kopia rows always carry a path).
    fn owns(&self, row: &ResolvedIdentity) -> bool {
        self.recorded.is_some() && self.recorded == RecordedIdentity::already_recorded(row)
    }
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
///   the policy's live-resolved identity structurally AND (inv. 3) that
///   identity is not a foreign cluster's AND is not already carried by a config-label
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
    policy_identity: &PolicyIdentity,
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
            let foreign = is_foreign_cluster(&policy_identity.hostname, repo_cluster);
            let mut matched: Vec<AdoptionCandidate> = candidates
                .into_iter()
                .filter(|c| !foreign && policy_identity.owns(&c.identity))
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
                history.scan_requested_identity == Some(policy_identity.label());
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

/// Whether a hostname is another cluster's under this repository's
/// `identityDefaults.cluster` (inv. 3). Only [`HostClass::ForeignCluster`]
/// refuses; `Bare`/`OwnCluster` do not.
fn is_foreign_cluster(hostname: &str, cluster: Option<&str>) -> bool {
    matches!(
        classify_hostname(hostname, cluster),
        HostClass::ForeignCluster { .. }
    )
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
