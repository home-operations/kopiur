//! The retention preview on the detail view: which GFS rules would keep this
//! one snapshot, computed with the prune's own bucketing.

use std::sync::Arc;

use chrono::{DateTime, Utc};

use kopiur_api::retention::{
    SnapshotRetentionView, retention_buckets, retention_group_key, retention_view, select_kept,
};
use kopiur_api::snapshot_policy::is_multi_repo;
use kopiur_api::{Snapshot, SnapshotPolicy};
use kopiur_ops::snapshots::{SnapshotListFilter, matches_filter};
use kopiur_ui_model::views::RetentionPreview;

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
///
/// [`policy_of`]: kopiur_ops::snapshots::policy_of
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
