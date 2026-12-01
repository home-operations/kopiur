//! The `Snapshot` endpoints: the filtered, paginated list and per-snapshot
//! detail (stats, lineage, retention preview, gates, log tail).
//!
//! # The list is capped, never truncated
//!
//! A cluster can hold tens of thousands of `Snapshot` CRs. Assembling all of
//! them into one JSON body would take the server and the browser down together,
//! and quietly returning the first N would be worse: a backup table that silently
//! dropped rows reads as "these are all my backups". So a filter that selects
//! more than `KOPIUR_UI_SNAPSHOT_LIST_CAP` rows is a 422 naming the filters that
//! would narrow it.
//!
//! # Redaction is at the edge, not in the middle
//!
//! `status.logTail` and `status.failure.message` are kopia's own output, which
//! can carry a presigned URL or a token echoed back in an error. Both go through
//! [`crate::auth::redact::redact_text`] on the way out — the last thing that
//! happens before they become JSON.

use std::sync::Arc;

use axum::extract::State;
use axum::{Json, Router, routing::get};
use chrono::{DateTime, Utc};
use serde::Deserialize;

use kopiur_api::common::RepositoryKind;
use kopiur_api::gates::GateScope;
use kopiur_api::retention::{
    SnapshotRetentionView, retention_buckets, retention_group_key, retention_view, select_kept,
};
use kopiur_api::snapshot::repository_ref_for;
use kopiur_api::snapshot_policy::is_multi_repo;
use kopiur_api::{Origin, Snapshot, SnapshotPhase, SnapshotPolicy};
use kopiur_ops::snapshots::{
    RepoFilter, SnapshotListFilter, matches_filter, matches_repository, policy_of,
    resolve_repo_filter_for, sort_key,
};
use kopiur_ui_model::views::{
    FailureView, Lineage, Page, PolicyRef, RetentionBucket, RetentionCandidate, RetentionPlan,
    RetentionPreview, SnapshotDetail, SnapshotRefView, SnapshotRow, SnapshotStatsView,
};

use crate::AppState;
use crate::api::problem::{ApiError, problem};
use crate::api::snapshot_sort::{parse_sort, sort_rows};
use crate::api::{
    RepositoryKindPath, UiPath, UiQuery, client_for, conditions_view, gate_hits, list_too_large,
    ops_ctx, origin_view, paginate, repo_ref_display, snapshot_phase_view,
};
use crate::auth::CurrentIdentity;
use crate::auth::identity::Identity;
use crate::auth::redact::redact_text;

/// How many rows a page holds when the caller does not say.
const DEFAULT_LIMIT: usize = 50;
/// The largest page a caller may ask for, however large a `limit` they send.
const MAX_LIMIT: usize = 500;

/// This module's routes, relative to `/api/v1`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/snapshots", get(list))
        .route("/snapshots/{namespace}/{name}", get(detail))
        .route("/snapshots/{namespace}/{name}/retention", get(retention))
}

/// The snapshot table's query string.
///
/// `repository`, `policy`, `origin` and `phase` each take a comma-separated
/// list and match a row holding **any** of the values; different parameters
/// still all have to match. A comma never appears in a Kubernetes name, a
/// phase or an origin, so the separator cannot collide with a value.
///
/// `deny_unknown_fields`: with nine optional parameters, a mistyped one is the
/// likeliest mistake a caller makes, and silently ignoring it would return a
/// wider set than was asked for — a snapshots table showing another
/// repository's rows under this repository's heading.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SnapshotQuery {
    /// Only snapshots in these repositories. Each entry is either qualified,
    /// in the form rows display a repository (`Repository/media/nas`,
    /// `ClusterRepository/shared`), or a bare name resolved with
    /// `repositoryKind` and `repositoryNamespace`.
    #[serde(default)]
    pub repository: Option<String>,
    /// Which repository CRD a bare `repository` entry names; defaults to
    /// `repository`.
    #[serde(default)]
    pub repository_kind: Option<RepositoryKindPath>,
    /// The namespace a bare `Repository` entry lives in; ignored for a
    /// `ClusterRepository`.
    #[serde(default)]
    pub repository_namespace: Option<String>,
    /// Only snapshots produced from these `SnapshotPolicy` names.
    #[serde(default)]
    pub policy: Option<String>,
    /// Only snapshots with these origins, as the wire values
    /// (`scheduled`/`manual`/`discovered`/`adopted`/`replicated`).
    #[serde(default)]
    pub origin: Option<String>,
    /// Only snapshots in these phases, as the wire view names
    /// (`succeeded`, `failed`, …) plus `unknown` for anything this build does
    /// not recognize.
    #[serde(default)]
    pub phase: Option<String>,
    /// Restrict to this namespace; absent lists cluster-wide.
    #[serde(default)]
    pub namespace: Option<String>,
    /// Only snapshots whose name contains this text, case-insensitively and
    /// literally. Empty or whitespace-only is no filter.
    #[serde(default)]
    pub q: Option<String>,
    /// Index of the first row to return.
    #[serde(default)]
    pub offset: Option<usize>,
    /// Maximum rows to return; clamped to [`MAX_LIMIT`].
    #[serde(default)]
    pub limit: Option<usize>,
    /// The column to order by before paging, `-` in front for descending
    /// (`-size`); absent is newest run first. See [`super::snapshot_sort`].
    #[serde(default)]
    pub sort: Option<String>,
}

/// The filters [`filter_rows`] applies, already parsed.
///
/// Separate from [`SnapshotQuery`] because parsing can fail with a 400 and
/// filtering cannot — once this exists, every remaining decision is total.
///
/// # Why the label filters are applied client-side
///
/// Each policy and origin is matched as exactly the `kopiur_ops::SnapshotListFilter`
/// the CLI builds from `--policy`/`--origin`, and the CLI hands that to the apiserver as a label
/// selector. This API cannot: reads go through [`crate::cache::Source`], whose
/// cache arm answers from reflector stores that hold whole kinds and have no
/// selector to push anywhere. So the same filter is evaluated here instead, by
/// [`matches_filter`] — the client-side twin of `label_selector`, which reads
/// the same two labels, with a test in `kopiur_ops` pinning the two against each
/// other. The alternative, re-deriving "is this the right policy?" locally, is
/// what let this endpoint filter origin on `status.origin` while the CLI
/// filtered it on the label.
#[derive(Debug, Clone, Default)]
pub struct ParsedFilter {
    /// The resolved repositories; a row in any of them matches, and none is no
    /// filter. Not a label filter: a produced snapshot records its repository
    /// in status, not in a label.
    pub repositories: Vec<RepoFilter>,
    /// The policies; a row from any of them matches, and none is no filter.
    pub policies: Vec<String>,
    /// The origins, likewise.
    pub origins: Vec<Origin>,
    /// The phases to match, likewise. Not a label filter either — the phase
    /// lives in status, so the CLI cannot select on it server-side and neither
    /// can this.
    pub phases: Vec<PhaseFilter>,
    /// Lowercased name substring, already trimmed; see [`name_filter`].
    pub name: Option<String>,
}

/// **Pure.** The `?q=` search as a filter: trimmed and lowercased, `None` when
/// there is nothing to search for. Matched literally — `%` is a character, not
/// a wildcard — because a name search should find the name typed.
pub fn name_filter(q: Option<&str>) -> Option<String> {
    q.map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase)
}

/// A phase the caller asked for.
///
/// `Unknown` is its own variant rather than a `SnapshotPhase::Unknown(String)`
/// because the caller is asking "show me everything this build cannot interpret",
/// not "show me the phase literally spelled `unknown`".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhaseFilter {
    /// One canonical phase.
    Exactly(SnapshotPhase),
    /// Any phase this build does not recognize.
    Unrecognized,
}

/// **Pure.** Parse a `?phase=` value.
///
/// The accepted values are the wire view's own camelCase names, so the string
/// the SPA received in a row is the string it can send back as a filter.
/// Exhaustive over [`SnapshotPhase`], so a new phase becomes filterable the
/// moment it is declared rather than silently matching nothing.
pub fn parse_phase(value: &str) -> Option<PhaseFilter> {
    if value == "unknown" {
        return Some(PhaseFilter::Unrecognized);
    }
    let phase = match value {
        "pending" => SnapshotPhase::Pending,
        "running" => SnapshotPhase::Running,
        "succeeded" => SnapshotPhase::Succeeded,
        "failed" => SnapshotPhase::Failed,
        "deleting" => SnapshotPhase::Deleting,
        "discovered" => SnapshotPhase::Discovered,
        "unchanged" => SnapshotPhase::Unchanged,
        _other => return None,
    };
    Some(PhaseFilter::Exactly(phase))
}

/// **Pure.** Whether a snapshot's phase satisfies the filter. Exhaustive over
/// both the filter and the phase.
fn phase_matches(snap: &Snapshot, filter: &PhaseFilter) -> bool {
    let Some(actual) = snap.status.as_ref().and_then(|s| s.phase.as_ref()) else {
        return false;
    };
    match filter {
        PhaseFilter::Exactly(wanted) => actual == wanted,
        PhaseFilter::Unrecognized => match actual {
            SnapshotPhase::Unknown(_) => true,
            SnapshotPhase::Pending
            | SnapshotPhase::Running
            | SnapshotPhase::Succeeded
            | SnapshotPhase::Failed
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unchanged => false,
        },
    }
}

/// **Pure.** The values of a comma-separated list parameter: trimmed, blanks
/// dropped, each kept once in the order given. Absent is the empty list.
pub fn list_values(value: Option<&str>) -> Vec<&str> {
    let mut values: Vec<&str> = Vec::new();
    for value in value.unwrap_or_default().split(',').map(str::trim) {
        if !value.is_empty() && !values.contains(&value) {
            values.push(value);
        }
    }
    values
}

/// One `?repository=` entry, before it is resolved against the cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoEntry<'a> {
    /// `Repository/<namespace>/<name>`.
    Namespaced {
        /// Where the `Repository` lives.
        namespace: &'a str,
        /// Its name.
        name: &'a str,
    },
    /// `ClusterRepository/<name>`.
    Cluster {
        /// Its name.
        name: &'a str,
    },
    /// A bare name, located by `repositoryKind`/`repositoryNamespace`.
    Bare(&'a str),
}

/// **Pure.** Parse one `?repository=` entry. The qualified forms are the ones
/// `SnapshotRow.repository` carries, so a row's repository can be sent back as
/// a filter as it is; `None` for anything else with a `/` in it.
pub fn parse_repo_entry(entry: &str) -> Option<RepoEntry<'_>> {
    let parts: Vec<&str> = entry.split('/').collect();
    match parts.as_slice() {
        [name] => Some(RepoEntry::Bare(name)),
        ["Repository", namespace, name] if !namespace.is_empty() && !name.is_empty() => {
            Some(RepoEntry::Namespaced { namespace, name })
        }
        ["ClusterRepository", name] if !name.is_empty() => Some(RepoEntry::Cluster { name }),
        _ => None,
    }
}

/// **Pure.** Whether a snapshot came from any of `policies` and has any of
/// `origins` — each value matched by the CLI's own [`matches_filter`].
fn labels_match(snap: &Snapshot, policies: &[String], origins: &[Origin]) -> bool {
    let policy_ok = policies.is_empty()
        || policies.iter().any(|policy| {
            matches_filter(
                snap,
                &SnapshotListFilter {
                    policy: Some(policy.clone()),
                    origin: None,
                },
            )
        });
    let origin_ok = origins.is_empty()
        || origins.iter().any(|origin| {
            matches_filter(
                snap,
                &SnapshotListFilter {
                    policy: None,
                    origin: Some(*origin),
                },
            )
        });
    policy_ok && origin_ok
}

/// **Pure.** Apply every parsed filter, newest run first.
pub fn filter_rows(snapshots: &[Arc<Snapshot>], filter: &ParsedFilter) -> Vec<Arc<Snapshot>> {
    let mut kept: Vec<Arc<Snapshot>> = snapshots
        .iter()
        .filter(|s| {
            filter.repositories.is_empty()
                || filter.repositories.iter().any(|r| matches_repository(s, r))
        })
        .filter(|s| labels_match(s, &filter.policies, &filter.origins))
        .filter(|s| filter.phases.is_empty() || filter.phases.iter().any(|p| phase_matches(s, p)))
        .filter(|s| {
            filter.name.as_ref().is_none_or(|needle| {
                s.metadata
                    .name
                    .as_deref()
                    .is_some_and(|name| name.to_lowercase().contains(needle.as_str()))
            })
        })
        .cloned()
        .collect();
    // Newest run first, with the CR name as the tiebreaker so two snapshots
    // that started in the same second do not swap places between polls.
    kept.sort_by(|a, b| {
        sort_key(b)
            .cmp(&sort_key(a))
            .then_with(|| a.metadata.name.cmp(&b.metadata.name))
    });
    kept
}

/// **Pure.** One snapshot as a table row.
pub fn view_row(snap: &Snapshot) -> SnapshotRow {
    let status = snap.status.as_ref();
    let info = status.and_then(|s| s.snapshot.as_ref());
    let timing = status.and_then(|s| s.timing.as_ref());
    let stats = status.and_then(|s| s.stats.as_ref());
    let namespace = snap.metadata.namespace.clone().unwrap_or_default();
    SnapshotRow {
        name: snap.metadata.name.clone().unwrap_or_default(),
        phase: status
            .and_then(|s| s.phase.as_ref())
            .map(snapshot_phase_view),
        origin: status.and_then(|s| s.origin).map(origin_view),
        policy: policy_of(snap).map(str::to_string),
        repository: repository_ref_for(snap).map(|r| repo_ref_display(&r, Some(&namespace))),
        kopia_snapshot_id: info.map(|i| i.kopia_snapshot_id.clone()),
        identity: info.map(|i| kopiur_api::identity::identity_string(&i.identity)),
        start_time: timing.and_then(|t| t.start_time.clone()),
        end_time: timing.and_then(|t| t.end_time.clone()),
        size_bytes: stats.and_then(|s| s.size_bytes),
        bytes_new: stats.and_then(|s| s.bytes_new),
        files_total: stats.and_then(files_total),
        files_failed: stats.and_then(|s| s.files_failed),
        // The observed kopia-side pin wins over the request: `spec.pin` is what
        // was asked for, `status.pinned` is what the repository actually holds.
        pinned: status.and_then(|s| s.pinned).unwrap_or(snap.spec.pin),
        deletion_policy: snap.spec.deletion_policy.map(|p| format!("{p:?}")),
        copied_from: status
            .and_then(|s| s.copied_from.as_ref())
            .map(|c| repo_ref_display(&c.repository, Some(&namespace))),
        namespace,
    }
}

/// **Pure.** How many files the run considered, summed from kopia's per-class
/// counters. `None` when the run recorded none of them, so an unreported count
/// never renders as a confident zero.
fn files_total(stats: &kopiur_api::snapshot::SnapshotStats) -> Option<i64> {
    let counters = [stats.files_new, stats.files_modified, stats.files_unchanged];
    if counters.iter().all(Option::is_none) {
        return None;
    }
    Some(counters.iter().map(|c| c.unwrap_or(0)).sum())
}

/// **Pure.** kopia's upload counters for one run.
fn stats_view(stats: &kopiur_api::snapshot::SnapshotStats) -> SnapshotStatsView {
    SnapshotStatsView {
        size_bytes: stats.size_bytes,
        bytes_new: stats.bytes_new,
        files_new: stats.files_new,
        files_modified: stats.files_modified,
        files_unchanged: stats.files_unchanged,
        files_failed: stats.files_failed,
    }
}

/// **Pure.** Structured failure detail, with kopia's own text redacted.
pub fn failure_view(f: &kopiur_api::common::FailureBlock) -> FailureView {
    FailureView {
        kopia_error_class: Some(f.kopia_error_class.clone()),
        message: Some(redact_text(&f.message)),
        exit_code: f.exit_code,
        retry_recommended: Some(f.retry_recommended),
        op: f.op.clone(),
    }
}

/// **Pure.** Where this snapshot came from and which snapshots are copies of it.
///
/// A copy records the *source* manifest id, which the destination's own id never
/// equals — `snapshot migrate` mints a new one — so the correlation is
/// `copiedFrom.sourceManifestId == this.kopiaSnapshotID`, one direction only.
pub fn view_lineage(snap: &Snapshot, siblings: &[Arc<Snapshot>]) -> Lineage {
    let status = snap.status.as_ref();
    let namespace = snap.metadata.namespace.clone().unwrap_or_default();
    let own_id = status
        .and_then(|s| s.snapshot.as_ref())
        .map(|i| i.kopia_snapshot_id.as_str());
    let copies = own_id
        .map(|id| {
            siblings
                .iter()
                .filter(|other| {
                    other
                        .status
                        .as_ref()
                        .and_then(|s| s.copied_from.as_ref())
                        .is_some_and(|c| c.source_manifest_id == id)
                })
                .map(|other| SnapshotRefView {
                    namespace: other.metadata.namespace.clone().unwrap_or_default(),
                    name: other.metadata.name.clone().unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default();
    let copied_from = status.and_then(|s| s.copied_from.as_ref());
    Lineage {
        copied_from_repository: copied_from
            .map(|c| repo_ref_display(&c.repository, Some(&namespace))),
        source_manifest_id: copied_from.map(|c| c.source_manifest_id.clone()),
        copies,
    }
}

/// **Pure.** Is this `Snapshot` in the population the prune will evaluate for
/// `policy_name`?
///
/// # The prune's rule, and only the prune's rule
///
/// `kopiur_controller::snapshot_policy` enumerates a policy's children with
/// `io::snapshot_children(ctx, &namespace, CONFIG_LABEL, &name)` — a
/// `CONFIG_LABEL=<policy>` selector, in the **policy's** namespace. So that is
/// what this asks, through [`matches_filter`], which `kopiur_ops` pins against
/// the server-side `label_selector` the CLI sends.
///
/// Deliberately **not** [`policy_of`], which prefers `spec.policyRef.name` and
/// falls back to the label. `policy_of` is the right answer to "which policy
/// does this row *display* as" — the user wrote the spec — but it is the wrong
/// answer to "will the prune for this policy evaluate this row". The two
/// disagree exactly mid-adoption, when a discovered snapshot's `spec.policyRef`
/// has been set and its label has not yet been rewritten: `policy_of` puts the
/// row in the new policy's buckets, where it competes for keep slots against
/// rows the operator is about to prune, while the operator's own selection has
/// never heard of it. A preview that answers about a set the prune will not
/// evaluate is the one thing this endpoint exists not to do.
pub fn selected_by_policy(snap: &Snapshot, policy_name: &str) -> bool {
    matches_filter(
        snap,
        &SnapshotListFilter {
            policy: Some(policy_name.to_string()),
            origin: None,
        },
    )
}

/// **Pure.** [`selected_by_policy`] over a candidate set — the rows the prune
/// would evaluate, out of the rows the caller listed.
pub fn policy_population<'a>(
    candidates: &'a [Arc<Snapshot>],
    policy_name: &str,
) -> impl Iterator<Item = &'a Snapshot> {
    // Owned so the returned iterator's lifetime is the candidates' alone; the
    // one allocation is per call, not per row.
    let wanted = policy_name.to_string();
    candidates
        .iter()
        .map(Arc::as_ref)
        .filter(move |s| selected_by_policy(s, &wanted))
}

/// **Pure.** Whether today's retention would keep this snapshot, and which rules
/// say so.
///
/// # The population and the bucketing are the prune's, not a second opinion
///
/// `kopiur_api::retention::retention_buckets` is what
/// `kopiur_controller::snapshot_policy::backups_to_delete` runs over: it admits
/// only `Succeeded` rows carrying controller-written provenance, excludes
/// terminating ones, falls back to `creationTimestamp` for a missing `endTime`,
/// reads `spec.pin` (never `status.pinned` — during an unpin the two disagree,
/// and the prune honours the spec), and splits the population **per source**,
/// and per `(source, repository)` while the policy is multi-repo.
///
/// That last part is the whole reason this shares code rather than approximating.
/// A flat run over a 7-PVC `pvcSelector` fan-out under `keepDaily: 7` finds seven
/// keepers — one day across all seven volumes — and reports the other 42 real,
/// protected restore points as `kept: false`. That is the #346 shape the
/// controller's own comment calls "silent data loss introduced by the fan-out",
/// and telling a user their backup is about to be deleted when it is not is the
/// same lie in the other direction.
///
/// Only the *target's own bucket* is evaluated: buckets are independent, so the
/// other buckets cannot change this row's verdict.
///
/// `None` when the policy configures no retention, when this snapshot is not in
/// the GFS population at all (a `Pending`, `Failed`, `Unchanged` or `Deleting`
/// row), or when it is not in the *policy's* population by
/// [`selected_by_policy`] — there is no answer to preview, and inventing one
/// would read as a guarantee.
pub fn view_retention_preview(
    snap: &Snapshot,
    policy: &SnapshotPolicy,
    peers: &[Arc<Snapshot>],
    now: DateTime<Utc>,
) -> Option<RetentionPreview> {
    let retention = policy.spec.retention.as_ref()?;
    let policy_is_multi = is_multi_repo(&policy.spec);
    let policy_name = policy.metadata.name.clone().unwrap_or_default();

    // The id the prune works in is the CR name, not the kopia manifest id.
    let target = snap.metadata.name.clone()?;
    // Not in the population → not previewable. Asked before bucketing so a row
    // the prune ignores never gets an answer about a set it is not in. Both
    // gates: the GFS one (phase + provenance) and the policy one (the label the
    // prune selects on).
    retention_view(snap)?;
    if !selected_by_policy(snap, &policy_name) {
        return None;
    }
    let bucket_key = retention_group_key(snap, policy_is_multi);

    // The peer set may or may not already contain this snapshot, depending on
    // how the caller assembled it; a duplicate would let one row compete with
    // itself for its own keep slot.
    let mut population: Vec<&Snapshot> = policy_population(peers, &policy_name)
        .filter(|p| p.metadata.name.as_deref() != Some(target.as_str()))
        .collect();
    population.push(snap);

    let buckets = retention_buckets(&population, policy_is_multi);
    let bucket = buckets.get(&bucket_key)?;

    let kept = select_kept(bucket, retention).keep.contains(&target);

    let mut attribution = bucket_rules(bucket, retention);
    // A pin keeps a snapshot no bucket selected, so `pinned` alone is a
    // complete reason; every other kept snapshot has at least one rule.
    Some(RetentionPreview {
        kept,
        reasons: attribution.remove(&target).unwrap_or_default(),
        computed_at: now.to_rfc3339(),
    })
}

/// **Pure.** Which rules hold each row of one bucket, and in which slot.
///
/// Keyed by CR name — the id the prune works in — and in the policy's own rule
/// order (`keepLatest`, `keepHourly`, `keepDaily`, …) so two rows' reason lists
/// read the same way.
///
/// # Why one pass per rule rather than one pass per row
///
/// Attribution re-runs the selection over the same bucket with one rule enabled
/// at a time: GFS buckets are a union, so a single-rule run answers "would THIS
/// rule alone have kept it" exactly, with no second implementation of the
/// bucketing to drift from `select_kept`. Running that per row would be O(rules
/// × rows²) on a bucket that can hold thousands of snapshots; running it once
/// per rule and reading each row's *position* out of the result is O(rules ×
/// rows log rows) and gives the slot for free.
///
/// The slot is that position, 1-based, in the rule's newest-first keep list —
/// `keepDaily slot 3` is the third-newest day `keepDaily` holds. That is the
/// number a user needs: it says how close a restore point is to ageing out,
/// which a bare rule name does not.
///
/// # The pin flag is dropped for the attribution runs; the ROW is not
///
/// A pinned row lands in `keep` whatever the rule says, so running attribution
/// with the flag on would credit every configured rule with a keep it did not
/// make. The flag is therefore cleared — and `pinned` prepended as its own,
/// slotless reason, an exemption from bucketing rather than a place in one.
///
/// The row itself stays in the counterfactual, and that is deliberate: the real
/// prune's `keep_per_period` also walks pinned rows when it fills a bucket, so
/// dropping them here would shift every younger row's slot to a number the
/// operator will not use. The consequence is that a pinned snapshot which
/// today's rules would ALSO have kept reports both reasons — `["pinned",
/// "keepDaily slot 1"]` — which is the useful answer, because it says unpinning
/// would not lose it. Both wire docs state this.
pub fn bucket_rules(
    bucket: &[SnapshotRetentionView],
    retention: &kopiur_api::common::Retention,
) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut out: std::collections::BTreeMap<String, Vec<String>> = bucket
        .iter()
        .filter(|v| v.pinned)
        .map(|v| (v.name.clone(), vec!["pinned".to_string()]))
        .collect();

    let unpinned: Vec<SnapshotRetentionView> = bucket
        .iter()
        .map(|v| SnapshotRetentionView {
            name: v.name.clone(),
            end_time: v.end_time,
            pinned: false,
        })
        .collect();
    for (name, only) in single_rule_policies(retention) {
        // `keep` is newest-first, so the index IS the slot.
        for (slot, id) in select_kept(&unpinned, &only).keep.iter().enumerate() {
            out.entry(id.clone())
                .or_default()
                .push(format!("{name} slot {}", slot + 1));
        }
    }
    out
}

/// **Pure.** The rows a plan for `snap` competes over: the policy's population,
/// with the subject deduplicated out and then pushed back in.
///
/// The peer set may or may not already contain the subject, depending on how the
/// caller assembled it, and a duplicate would let one row compete with itself
/// for its own keep slot.
///
/// One assembly, two readers — [`view_retention_plan`] renders it and
/// [`plan_candidate_count`] measures it — so the cap counts exactly the rows
/// that would be rendered rather than an approximation of them.
fn plan_population<'a>(
    snap: &'a Snapshot,
    policy_name: &str,
    peers: &'a [Arc<Snapshot>],
) -> Vec<&'a Snapshot> {
    let target = snap.metadata.name.as_deref();
    let mut population: Vec<&Snapshot> = policy_population(peers, policy_name)
        .filter(|p| p.metadata.name.as_deref() != target)
        .collect();
    population.push(snap);
    population
}

/// **Pure.** How many candidates a plan for `snap` would carry — the number
/// [`plan_too_large`] is measured against.
///
/// Counted through `retention_buckets`, so rows the prune would not evaluate
/// (wrong phase, no provenance, terminating) are not counted: the cap bounds the
/// *response*, and those rows never reach it.
pub fn plan_candidate_count(
    snap: &Snapshot,
    policy: &SnapshotPolicy,
    peers: &[Arc<Snapshot>],
) -> usize {
    let policy_name = policy.metadata.name.clone().unwrap_or_default();
    let population = plan_population(snap, &policy_name, peers);
    retention_buckets(&population, is_multi_repo(&policy.spec))
        .values()
        .map(Vec::len)
        .sum()
}

/// **Pure.** Every snapshot competing for the same buckets as `snap`, with the
/// verdict today's selection gives each.
///
/// The population, the bucketing and the selection are all the prune's own — see
/// [`view_retention_preview`] for why sharing them is the whole point — and this
/// simply reports EVERY bucket rather than only the subject's, because the
/// screen it feeds is "which snapshots will this policy keep", not "will it keep
/// this one".
///
/// `namespace` is the namespace `peers` was listed in — the **policy's**, which
/// is where the prune enumerates, and which every candidate therefore shares.
///
/// `None` when `snap` is not in the GFS population at all (a `Pending`,
/// `Failed`, `Unchanged` or `Deleting` row, or one with no controller-written
/// provenance), or when the prune for this policy would not select it
/// ([`selected_by_policy`]). The subject has to be in the set for the plan to be
/// *about* it; answering with a plan it does not appear in would read as "your
/// snapshot is being pruned".
pub fn view_retention_plan(
    snap: &Snapshot,
    namespace: &str,
    policy: &SnapshotPolicy,
    peers: &[Arc<Snapshot>],
    now: DateTime<Utc>,
) -> Option<RetentionPlan> {
    let target = snap.metadata.name.clone()?;
    retention_view(snap)?;
    let policy_name = policy.metadata.name.clone().unwrap_or_default();
    if !selected_by_policy(snap, &policy_name) {
        return None;
    }

    let policy_is_multi = is_multi_repo(&policy.spec);
    let population = plan_population(snap, &policy_name, peers);

    // An absent `spec.retention` is not "prune everything": the operator only
    // runs a selection when retention is configured, so the honest plan is every
    // candidate kept, flagged `unbounded` so the SPA can say why.
    let retention = policy.spec.retention.clone().unwrap_or_default();
    let unbounded = policy.spec.retention.is_none();

    let buckets = retention_buckets(&population, policy_is_multi)
        .into_iter()
        .map(|(key, mut rows)| {
            // The selection kernel's own order: newest first, ties broken by id.
            rows.sort_by(|a, b| {
                b.end_time
                    .cmp(&a.end_time)
                    .then_with(|| a.name.cmp(&b.name))
            });
            let kept: std::collections::BTreeSet<String> = if unbounded {
                rows.iter().map(|v| v.name.clone()).collect()
            } else {
                select_kept(&rows, &retention).keep.into_iter().collect()
            };
            let mut rules = if unbounded {
                std::collections::BTreeMap::new()
            } else {
                bucket_rules(&rows, &retention)
            };
            RetentionBucket {
                candidates: rows
                    .into_iter()
                    .map(|v| RetentionCandidate {
                        kept: kept.contains(&v.name),
                        rules: rules.remove(&v.name).unwrap_or_default(),
                        subject: v.name == target,
                        end_time: v.end_time.to_rfc3339(),
                        pinned: v.pinned,
                        namespace: namespace.to_string(),
                        name: v.name,
                    })
                    .collect(),
                key,
            }
        })
        .collect();

    Some(RetentionPlan {
        buckets,
        policy: PolicyRef {
            namespace: policy
                .metadata
                .namespace
                .clone()
                .unwrap_or_else(|| namespace.to_string()),
            name: policy.metadata.name.clone().unwrap_or_default(),
        },
        computed_at: now.to_rfc3339(),
        unbounded,
    })
}

/// **Pure.** Each configured GFS rule on its own, for reason attribution.
///
/// Exhaustive by construction: every field of
/// [`Retention`](kopiur_api::common::Retention) appears, so a new rule is a
/// compile error here rather than a silently unattributed keep.
fn single_rule_policies(
    retention: &kopiur_api::common::Retention,
) -> Vec<(&'static str, kopiur_api::common::Retention)> {
    let blank = kopiur_api::common::Retention {
        keep_latest: None,
        keep_hourly: None,
        keep_daily: None,
        keep_weekly: None,
        keep_monthly: None,
        keep_annual: None,
    };
    let mut out = Vec::new();
    if retention.keep_latest.is_some() {
        out.push((
            "keepLatest",
            kopiur_api::common::Retention {
                keep_latest: retention.keep_latest,
                ..blank.clone()
            },
        ));
    }
    if retention.keep_hourly.is_some() {
        out.push((
            "keepHourly",
            kopiur_api::common::Retention {
                keep_hourly: retention.keep_hourly,
                ..blank.clone()
            },
        ));
    }
    if retention.keep_daily.is_some() {
        out.push((
            "keepDaily",
            kopiur_api::common::Retention {
                keep_daily: retention.keep_daily,
                ..blank.clone()
            },
        ));
    }
    if retention.keep_weekly.is_some() {
        out.push((
            "keepWeekly",
            kopiur_api::common::Retention {
                keep_weekly: retention.keep_weekly,
                ..blank.clone()
            },
        ));
    }
    if retention.keep_monthly.is_some() {
        out.push((
            "keepMonthly",
            kopiur_api::common::Retention {
                keep_monthly: retention.keep_monthly,
                ..blank.clone()
            },
        ));
    }
    if retention.keep_annual.is_some() {
        out.push((
            "keepAnnual",
            kopiur_api::common::Retention {
                keep_annual: retention.keep_annual,
                ..blank
            },
        ));
    }
    out
}

/// **Pure.** Whether the UI may open a browse session against this snapshot, and
/// why not when it may not.
///
/// Browsing needs a kopia manifest that still exists, which is exactly the
/// terminal-with-content phases. Exhaustive over [`SnapshotPhase`] — a new phase
/// must state whether its content is readable before it compiles.
pub fn browsability(snap: &Snapshot) -> (bool, Option<String>) {
    let status = snap.status.as_ref();
    let phase = status.and_then(|s| s.phase.as_ref());
    let has_id = status
        .and_then(|s| s.snapshot.as_ref())
        .is_some_and(|i| !i.kopia_snapshot_id.is_empty());

    let blocker = match phase {
        Some(SnapshotPhase::Succeeded) | Some(SnapshotPhase::Discovered) => {
            if has_id {
                None
            } else {
                Some(
                    "This snapshot has no kopia manifest ID yet. Wait for the operator to finish with it."
                        .to_string(),
                )
            }
        }
        Some(SnapshotPhase::Pending) => {
            Some("This backup has not started, so no files exist to browse yet.".to_string())
        }
        Some(SnapshotPhase::Running) => Some(
            "This backup is still running. Browsing becomes available once it succeeds."
                .to_string(),
        ),
        Some(SnapshotPhase::Failed) => Some(
            "This backup failed, so it wrote no snapshot to browse. Fix the cause below and run \
             it again."
                .to_string(),
        ),
        Some(SnapshotPhase::Deleting) => Some("This snapshot is being deleted.".to_string()),
        Some(SnapshotPhase::Unchanged) => Some(
            "Nothing changed since the previous backup, so no snapshot was written. Browse the \
             previous one."
                .to_string(),
        ),
        Some(SnapshotPhase::Unknown(raw)) => Some(format!(
            "This UI does not recognize phase {raw}. Upgrade kopiur-ui to the operator's \
             version to browse it."
        )),
        None => Some("The operator has not reported on this snapshot yet.".to_string()),
    };
    (blocker.is_none(), blocker)
}

/// **Pure.** Everything the snapshot detail screen shows.
pub fn view_detail(
    snap: &Snapshot,
    siblings: &[Arc<Snapshot>],
    policy: Option<&SnapshotPolicy>,
    policy_snapshots: &[Arc<Snapshot>],
    now: DateTime<Utc>,
) -> SnapshotDetail {
    let status = snap.status.as_ref();
    let (browsable, browse_blocker) = browsability(snap);
    let conditions = status.map(|s| s.conditions.as_slice()).unwrap_or_default();
    SnapshotDetail {
        row: view_row(snap),
        stats: status.and_then(|s| s.stats.as_ref()).map(stats_view),
        duration_seconds: status
            .and_then(|s| s.timing.as_ref())
            .and_then(|t| t.duration_seconds),
        sources: status
            .and_then(|s| s.resolved.as_ref())
            .map(|r| {
                r.sources
                    .iter()
                    .filter_map(|s| s.source_path.clone().or_else(|| s.pvc.clone()))
                    .collect()
            })
            .unwrap_or_default(),
        lineage: view_lineage(snap, siblings),
        retention_preview: policy
            .and_then(|p| view_retention_preview(snap, p, policy_snapshots, now)),
        failure: status.and_then(|s| s.failure.as_ref()).map(failure_view),
        log_tail: status
            .and_then(|s| s.log_tail.as_deref())
            .map(|t| t.lines().map(redact_text).collect())
            .unwrap_or_default(),
        conditions: conditions_view(conditions),
        gates: gate_hits(conditions, GateScope::covers_snapshot),
        browsable,
        browse_blocker,
    }
}

/// Turn the query string into a filter, resolving the repository against the
/// cluster (its UID is what discovered snapshots carry as a label).
async fn parse_query(
    app: &AppState,
    client: kube::Client,
    q: &SnapshotQuery,
) -> Result<ParsedFilter, ApiError> {
    let mut repositories = Vec::new();
    for entry in list_values(q.repository.as_deref()) {
        let (name, kind, namespace) =
            match parse_repo_entry(entry).ok_or_else(|| bad_repository(entry))? {
                RepoEntry::Namespaced { namespace, name } => {
                    (name, RepositoryKind::Repository, namespace)
                }
                RepoEntry::Cluster { name } => (name, RepositoryKind::ClusterRepository, ""),
                RepoEntry::Bare(name) => {
                    let kind = q
                        .repository_kind
                        .unwrap_or(RepositoryKindPath::Repository)
                        .kind();
                    // A bare name lives where the caller says, else in the
                    // listing's namespace: on a cluster-wide list it would
                    // otherwise resolve against the operator's namespace, which is
                    // almost never where the repository is.
                    let namespace = match kind {
                        RepositoryKind::Repository => q
                            .repository_namespace
                            .as_deref()
                            .or(q.namespace.as_deref())
                            .ok_or_else(repository_namespace_required)?,
                        RepositoryKind::ClusterRepository => "",
                    };
                    (name, kind, namespace)
                }
            };
        let ctx = ops_ctx(&app.cfg, client.clone(), Some(namespace));
        repositories.push(
            resolve_repo_filter_for(
                &ctx,
                name,
                kind,
                match kind {
                    RepositoryKind::Repository => Some(namespace),
                    RepositoryKind::ClusterRepository => None,
                },
            )
            .await?,
        );
    }

    let origins = list_values(q.origin.as_deref())
        .into_iter()
        .map(|value| Origin::parse(value).ok_or_else(|| bad_origin(value)))
        .collect::<Result<Vec<_>, _>>()?;
    let phases = list_values(q.phase.as_deref())
        .into_iter()
        .map(|value| parse_phase(value).ok_or_else(|| bad_phase(value)))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(ParsedFilter {
        repositories,
        policies: list_values(q.policy.as_deref())
            .into_iter()
            .map(str::to_string)
            .collect(),
        origins,
        phases,
        name: name_filter(q.q.as_deref()),
    })
}

/// `GET /api/v1/snapshots?...`
async fn list(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiQuery(q): UiQuery<SnapshotQuery>,
) -> Result<Json<Page<SnapshotRow>>, ApiError> {
    let client = client_for(&app, &id)?;
    let filter = parse_query(&app, client.clone(), &q).await?;
    let snapshots = app
        .source
        .list::<Snapshot>(&id, &client, q.namespace.as_deref())
        .await?;

    let matched = filter_rows(&snapshots, &filter);
    if matched.len() > app.cfg.snapshot_list_cap {
        return Err(list_too_large(
            "snapshots",
            matched.len(),
            app.cfg.snapshot_list_cap,
        ));
    }

    let rows: Vec<SnapshotRow> = matched.iter().map(|s| view_row(s)).collect();
    Ok(Json(sorted_page(rows, &q)?))
}

/// **Pure.** The window `q` asks for, taken after ordering by its `sort`, so
/// page two continues page one's order rather than the default one.
pub fn sorted_page(
    mut rows: Vec<SnapshotRow>,
    q: &SnapshotQuery,
) -> Result<Page<SnapshotRow>, ApiError> {
    sort_rows(&mut rows, parse_sort(q.sort.as_deref())?);
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    Ok(paginate(rows, q.offset.unwrap_or(0), limit))
}

/// `GET /api/v1/snapshots/{namespace}/{name}`
async fn detail(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiPath((namespace, name)): UiPath<(String, String)>,
) -> Result<Json<SnapshotDetail>, ApiError> {
    let client = client_for(&app, &id)?;
    let snap = app
        .source
        .get::<Snapshot>(&id, &client, Some(&namespace), &name)
        .await?
        .ok_or_else(|| snapshot_not_found(&namespace, &name))?;

    // Siblings are read in the snapshot's own namespace: a replication copy CR
    // is minted next to the repository it lands in, and the lineage screen shows
    // what this caller can actually navigate to.
    let siblings = app
        .source
        .list::<Snapshot>(&id, &client, Some(&namespace))
        .await?;

    let policy = match resolve_policy(&app, &id, &client, &snap, &namespace).await? {
        Some(policy) => policy,
        None => {
            return Ok(Json(view_detail(&snap, &siblings, None, &[], Utc::now())));
        }
    };
    // The retention preview must see the same population the operator's prune
    // does — which is a LIST in the POLICY's namespace, not this snapshot's. The
    // two coincide for every ordinary snapshot, so the rows already in hand are
    // reused rather than re-listed; a cross-namespace `policyRef` (nothing in
    // `validate::snapshot` forbids one) takes the second read.
    let peers = policy_peers(
        &app,
        &id,
        &client,
        &policy,
        &namespace,
        Some((namespace.as_str(), &siblings)),
    )
    .await?;

    Ok(Json(view_detail(
        &snap,
        &siblings,
        Some(&policy),
        &peers,
        Utc::now(),
    )))
}

/// The rows the prune would evaluate for `policy`, read as the caller.
///
/// Two things this gets right that the old inline filter did not:
///
/// * **Where.** The controller enumerates a policy's children in the *policy's*
///   namespace. A `Snapshot` in `ns-a` naming a policy in `ns-b` was previously
///   previewed against `ns-a`'s rows while the operator pruned `ns-b`'s.
/// * **Which.** [`selected_by_policy`] — the `CONFIG_LABEL` the prune selects
///   on — rather than `policy_of`'s spec-first display precedence.
///
/// `already_listed` is a `(namespace, rows)` pair the caller has in hand; it is
/// used only when that namespace is the policy's, so the ordinary same-namespace
/// case costs no extra read.
async fn policy_peers(
    app: &AppState,
    id: &Identity,
    client: &kube::Client,
    policy: &SnapshotPolicy,
    fallback_namespace: &str,
    already_listed: Option<(&str, &[Arc<Snapshot>])>,
) -> Result<Vec<Arc<Snapshot>>, ApiError> {
    let policy_name = policy.metadata.name.clone().unwrap_or_default();
    let policy_ns = policy
        .metadata
        .namespace
        .as_deref()
        .unwrap_or(fallback_namespace);

    let listed = match already_listed {
        Some((ns, rows)) if ns == policy_ns => rows.to_vec(),
        _ => {
            app.source
                .list::<Snapshot>(id, client, Some(policy_ns))
                .await?
        }
    };
    Ok(listed
        .iter()
        .filter(|s| selected_by_policy(s, &policy_name))
        .cloned()
        .collect())
}

/// `GET /api/v1/snapshots/{namespace}/{name}/retention`
///
/// The whole bucket, not one verdict: which snapshots this policy will keep and
/// which it will prune. Its own route rather than a field on the detail because
/// it is a different question with a different cost — a fan-out policy's plan is
/// every child of the policy, and the detail screen should not pay for it on
/// every open.
async fn retention(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiPath((namespace, name)): UiPath<(String, String)>,
) -> Result<Json<RetentionPlan>, ApiError> {
    let client = client_for(&app, &id)?;
    let snap = app
        .source
        .get::<Snapshot>(&id, &client, Some(&namespace), &name)
        .await?
        .ok_or_else(|| snapshot_not_found(&namespace, &name))?;

    let policy = resolve_policy(&app, &id, &client, &snap, &namespace)
        .await?
        .ok_or_else(|| no_governing_policy(&snap, &namespace, &name))?;

    // The same population the detail's preview uses, which is the same one the
    // operator's prune uses: the policy's `CONFIG_LABEL` children, in the
    // policy's own namespace.
    let peers = policy_peers(&app, &id, &client, &policy, &namespace, None).await?;
    let policy_ns = policy.metadata.namespace.as_deref().unwrap_or(&namespace);

    // Counted before projecting: the whole point of a plan is that a bucket is
    // shown whole, so it cannot be truncated — but it can be refused. Ahead of
    // the subject's own gates, because a population this size is too large to
    // assemble whichever answer the subject would have earned.
    let candidates = plan_candidate_count(&snap, &policy, &peers);
    if candidates > app.cfg.snapshot_list_cap {
        return Err(plan_too_large(candidates, app.cfg.snapshot_list_cap));
    }

    view_retention_plan(&snap, policy_ns, &policy, &peers, Utc::now())
        .map(Json)
        .ok_or_else(|| not_retention_governed(&snap, &policy, &namespace, &name))
}

/// The 422 a retention plan answers when the policy's population is larger than
/// this deployment will assemble.
///
/// A refusal, never a truncation — and deliberately not `limit`/`offset` over
/// candidates either. A partial bucket misreports which rows are kept: the
/// verdicts in a GFS bucket are decided by the whole bucket competing, so half a
/// bucket is not half an answer, it is a different answer. Showing one would be
/// exactly the lie this endpoint exists to prevent.
///
/// The cap is `KOPIUR_UI_SNAPSHOT_LIST_CAP`, the same knob `/snapshots` already
/// refuses on, so an operator has one number to reason about rather than two.
fn plan_too_large(candidates: usize, cap: usize) -> ApiError {
    problem(
        422,
        "plan-too-large",
        format!(
            "This policy has {candidates} snapshots, more than the {cap} this UI will plan at \
             once."
        ),
        "A plan must show each bucket whole; a partial one would show the wrong keeps and \
         prunes.",
        format!(
            "browse the rows with /api/v1/snapshots?policy=<name>, or raise \
             KOPIUR_UI_SNAPSHOT_LIST_CAP above {candidates}"
        ),
    )
}

/// The 422 for a snapshot no `SnapshotPolicy` governs, or whose policy this
/// caller cannot read.
///
/// Two causes, one status, deliberately different text: "this snapshot has no
/// recipe" and "you cannot see its recipe" send a user to two different places.
fn no_governing_policy(snap: &Snapshot, namespace: &str, name: &str) -> ApiError {
    match snap.spec.policy_ref.as_ref() {
        None => problem(
            422,
            "no-retention-policy",
            format!("Snapshot {namespace}/{name} is not governed by a SnapshotPolicy."),
            "Retention comes from a SnapshotPolicy, and this snapshot names none.",
            "check the repository's catalog settings, or set spec.policyRef",
        ),
        Some(policy_ref) => problem(
            422,
            "no-retention-policy",
            format!(
                "The SnapshotPolicy {} that governs {namespace}/{name} could not be read.",
                policy_ref.name
            ),
            "It was deleted, or you may not read SnapshotPolicies in that namespace.",
            "ask for `get` on snapshotpolicies in that namespace, or check the policy still \
             exists",
        ),
    }
}

/// The 422 for a snapshot the prune does not evaluate at all.
///
/// Two reasons, deliberately different text, because they send a user to two
/// different places: the row is outside the GFS population (wrong phase, or no
/// controller-written provenance), or it is outside *this policy's* population
/// (the `CONFIG_LABEL` the prune selects on does not name this policy, which is
/// what a snapshot mid-adoption looks like).
fn not_retention_governed(
    snap: &Snapshot,
    policy: &SnapshotPolicy,
    namespace: &str,
    name: &str,
) -> ApiError {
    use kopiur_api::common::PhaseLabel as _;
    let policy_name = policy.metadata.name.clone().unwrap_or_default();
    if retention_view(snap).is_some() && !selected_by_policy(snap, &policy_name) {
        return problem(
            422,
            "not-retention-governed",
            format!(
                "Snapshot {namespace}/{name} names SnapshotPolicy {policy_name}, but the \
                 policy's retention does not select it yet."
            ),
            "Its kopiur config label does not name this policy yet; it is still being adopted.",
            "wait for the adoption to finish, then open the plan again",
        );
    }
    let phase = snap
        .status
        .as_ref()
        .and_then(|s| s.phase.as_ref())
        .map(|p| p.label().to_string())
        .unwrap_or_else(|| "unreconciled".to_string());
    problem(
        422,
        "not-retention-governed",
        format!("Snapshot {namespace}/{name} is {phase}, so GFS retention does not evaluate it."),
        "Only succeeded snapshots count toward retention.",
        "open the retention plan from a succeeded snapshot of the same policy",
    )
}

/// The `SnapshotPolicy` governing this snapshot, when it names one the caller can
/// read.
///
/// A missing or unreadable policy is not an error: a discovered snapshot has no
/// policy at all, and one whose recipe was deleted still has a detail screen —
/// it simply has no retention preview.
async fn resolve_policy(
    app: &AppState,
    id: &Identity,
    client: &kube::Client,
    snap: &Snapshot,
    namespace: &str,
) -> Result<Option<Arc<SnapshotPolicy>>, ApiError> {
    let Some(policy_ref) = snap.spec.policy_ref.as_ref() else {
        return Ok(None);
    };
    let policy_ns = policy_ref.namespace.as_deref().unwrap_or(namespace);
    match app
        .source
        .get::<SnapshotPolicy>(id, client, Some(policy_ns), &policy_ref.name)
        .await
    {
        Ok(found) => Ok(found),
        // A caller who may read the snapshot but not its recipe sees the
        // snapshot, minus the part the recipe would have told them.
        Err(e) if e.kind() == kopiur_ops::OpsErrorKind::Forbidden => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The 400 for a `?repository=` with nowhere to look it up.
fn repository_namespace_required() -> ApiError {
    problem(
        400,
        "repository-namespace-required",
        "Filtering by a namespaced Repository needs to know which namespace it is in.",
        "Two namespaces may each hold a Repository with that name.",
        "add ?repositoryNamespace=<namespace>, or ?repositoryKind=cluster-repository for a \
         ClusterRepository",
    )
}

/// The 400 for an origin nothing produces.
fn bad_origin(value: &str) -> ApiError {
    problem(
        400,
        "invalid-filter",
        format!("`{value}` is not a snapshot origin."),
        "It is not a value snapshots carry.",
        "use one of scheduled, manual, discovered, adopted or replicated",
    )
}

/// The 400 for a repository entry in neither accepted form.
fn bad_repository(value: &str) -> ApiError {
    problem(
        400,
        "invalid-filter",
        format!("`{value}` is not a repository this filter can read."),
        "A repository is named bare, or qualified the way rows show it.",
        "use a name, Repository/<namespace>/<name>, or ClusterRepository/<name>",
    )
}

/// The 400 for a phase nothing produces.
fn bad_phase(value: &str) -> ApiError {
    problem(
        400,
        "invalid-filter",
        format!("`{value}` is not a snapshot phase."),
        "It is not a value snapshots carry.",
        "use one of pending, running, succeeded, failed, deleting, discovered, unchanged, or \
         unknown (a phase this UI does not recognize)",
    )
}

/// The 404 for a snapshot that is not there.
fn snapshot_not_found(namespace: &str, name: &str) -> ApiError {
    problem(
        404,
        "not-found",
        format!("There is no Snapshot called {name} in namespace {namespace}."),
        "It was pruned by retention, deleted, or never existed.",
        "reload the snapshots list",
    )
}

#[cfg(test)]
mod tests;
