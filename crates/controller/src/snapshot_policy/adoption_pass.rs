//! One auto-adoption pass for a live `SnapshotPolicy` (M6, #210): per READY
//! target, gate → candidate LIST → pure plan → execute → scan request + wave
//! observability; then the retention-gate observability and the guarded
//! `status.adoption` summary.

use chrono::Utc;
use kube::Api;

use kopiur_api::{Snapshot, SnapshotPolicy};

use super::adopt::{execute_adoptions, list_adoption_candidates, own_snapshot_ids_and_history};
use super::readiness::PolicyRepoTarget;
use super::reconcile::PolicyPass;
use super::{SnapshotRetentionView, retention_view};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;

/// What one target's adoption pass contributed, aggregated by [`run_adoption`].
struct AdoptionOutcome {
    adopted: u64,
    requested_scan: bool,
    skipped_by_retention: u64,
    /// This target's scan-outcome counts (pre-own-id/retention filters), summed
    /// across targets into `status.adoption.lastScanMatched`/`lastScanUnmatched`.
    identity_matched: u32,
    unmatched: u32,
    identity: String,
}

/// Shared, per-pass inputs threaded to each target's adoption pass — one
/// struct so [`adoption_pass_for_target`] stays under the argument lint and a
/// new shared input cannot be threaded to only SOME targets.
struct AdoptionShared<'a> {
    own_ids: &'a std::collections::BTreeSet<String>,
    has_history: bool,
    scan_requested_identity: Option<&'a str>,
    gate: &'a crate::adoption::AdoptionRetentionGate<'a>,
    now: &'a str,
    multi: bool,
}

/// One repository's slice of the adoption pass: gate → candidate LIST → pure
/// plan → execute → scan request + wave observability. `Ok(None)` when this
/// target's gates keep adoption inert (effective policy `Ignore`, or no
/// resolvable identity to match against).
async fn adoption_pass_for_target(
    ctx: &Context,
    config: &SnapshotPolicy,
    namespace: &str,
    name: &str,
    t: &PolicyRepoTarget,
    shared: AdoptionShared<'_>,
) -> Result<Option<AdoptionOutcome>> {
    use kopiur_api::common::SnapshotAdoption;

    // 1. Gate: only when the effective adoption policy (policy → repo → default)
    //    is Adopt. An unresolved identity (nothing to match against) is inert.
    let route = t.repo.route()?;
    match crate::adoption::adoption_in(
        config.spec.adoption,
        t.repo.catalog.as_ref(),
        &route,
        t.repo.mode,
    ) {
        SnapshotAdoption::Adopt => {}
        SnapshotAdoption::Ignore => return Ok(None),
    }
    let Some(policy_identity) = t.resolved.identity.as_ref() else {
        return Ok(None);
    };
    // Rows carry the name kopia recorded, which this repository may map.
    let policy_identity = crate::adoption::PolicyIdentity::new(&route, policy_identity)
        .map_err(|e| Error::Validation(e.to_string()))?;

    // 2. LIST discovered candidates cluster-wide (inv. 1), scoped to THIS repo.
    let repo_uid = t.repo.owner_ref.uid.as_str();
    let candidates = list_adoption_candidates(ctx, repo_uid).await?;
    let repo_cluster = t
        .repo
        .identity_defaults
        .as_ref()
        .and_then(|d| d.cluster.as_deref());

    // 4. Plan (pure).
    let plan = crate::adoption::plan_adoption(
        SnapshotAdoption::Adopt,
        &policy_identity,
        repo_cluster,
        candidates,
        &crate::adoption::AdoptionHistory {
            own_snapshot_ids: shared.own_ids,
            has_history: shared.has_history,
            scan_requested_identity: shared.scan_requested_identity,
        },
        shared.gate,
    );

    // 5. Execute adoptions (inv. 4: create → ensure-status → delete discovered).
    let adopted = execute_adoptions(ctx, config, namespace, repo_uid, &t.rref, &plan.adopt).await?;
    let identity_str = policy_identity.label().to_string();

    // Multi-repo: `status.adoption.scanRequestedIdentity` is single-valued, so
    // the once-per-(policy, identity) no-match scan arm cannot keep its
    // guarantee across N per-repo identities (two repos would alternate the
    // stamp and re-request forever). Restrict that arm to the single-repo
    // shape — byte-identical there; adoption-WAVE scan requests (adopted > 0)
    // keep firing for every repo and converge on their own. Per-repo scan
    // bookkeeping rides M10's per-repo status wire.
    let request_scan = if shared.multi {
        !plan.adopt.is_empty()
    } else {
        plan.request_scan
    };

    // 6. On-demand catalog-scan request (stamp + Normal event).
    if request_scan {
        io::request_catalog_scan(&ctx.client, &t.rref, namespace, shared.now).await?;
        io::publish_normal_event(
            ctx,
            config,
            crate::consts::ADOPTION_SCAN_REQUESTED_REASON,
            crate::consts::AWAIT_CATALOG_SCAN_ACTION,
            &format!(
                "requested a catalog scan on repository {} to find snapshots matching identity \
                 {identity_str} for adoption",
                t.rref.name
            ),
        )
        .await;
    }

    // 7. Adoption-wave observability (metric + Normal event).
    if adopted > 0 {
        ctx.metrics.inc_snapshots_adopted(config, adopted);
        io::publish_normal_event(
            ctx,
            config,
            crate::consts::SNAPSHOTS_ADOPTED_REASON,
            crate::consts::REVIEW_ADOPTION_ACTION,
            &crate::adoption::adoption_event_message(adopted, &identity_str),
        )
        .await;
        tracing::info!(policy = %name, adopted, identity = %identity_str, "auto-adopted discovered snapshots");
    }

    Ok(Some(AdoptionOutcome {
        adopted,
        requested_scan: request_scan,
        skipped_by_retention: plan.skipped_by_retention,
        identity_matched: plan.identity_matched,
        unmatched: plan.unmatched,
        identity: identity_str,
    }))
}

/// Run one auto-adoption pass for a live `SnapshotPolicy` (M6, fixes #210),
/// AFTER the retention block (inv. 6). `reconcile_inner` only gains the call.
///
/// Loops the (repository, per-repo identity) pairs `reconcile_inner` resolved
/// (#368) — the READY subset only, since adopting against a down repository
/// has nothing to match and its discovered rows aren't going anywhere: each
/// repository's discovered rows are matched against the identity resolved
/// under THAT repository's `identityDefaults`. For the single-repo shape this
/// is exactly one iteration — behavior byte-identical to before.
///
/// `policy_is_multi` is the POLICY shape ([`kopiur_api::is_multi_repo`]), not
/// `targets.len() > 1`: a two-repo policy with one repo down still has a
/// single-valued `status.adoption.scanRequestedIdentity` that cannot keep the
/// once-per-identity no-match-scan guarantee, so the multi restriction must
/// not silently lift while the fleet is degraded.
///
/// Returns `Some(requeue)` when this pass adopted rows OR stamped an on-demand
/// catalog-scan request (a belt requeue so the wave settles promptly); `None`
/// means nothing happened — fall through to the normal steady-state return.
///
/// `backups` is the retention pass's `CONFIG_LABEL` child population, reused
/// here to derive this policy's own kopia ids + whether it has any history
/// (never re-enumerated). The discovered candidates come from a SEPARATE
/// install-scope-wide enumeration per repository
/// ([`list_adoption_candidates`] — reflector store when synced, live LIST
/// otherwise, #382 M3).
pub(super) async fn run_adoption(
    pass: &PolicyPass<'_>,
    targets: &[&PolicyRepoTarget],
    policy_is_multi: bool,
    backups: &[Snapshot],
) -> Result<Option<std::time::Duration>> {
    let PolicyPass {
        ctx,
        config,
        ref api,
        ref namespace,
        ref name,
        ref current,
        ..
    } = *pass;
    let current = current.as_ref();
    // Own kopia ids + history from the retention child LIST (no re-LIST) —
    // shared across targets: kopia snapshot ids are unique per row regardless
    // of which repository holds them.
    let (own_ids, has_history) = own_snapshot_ids_and_history(backups);
    let scan_requested_identity = config
        .status
        .as_ref()
        .and_then(|s| s.adoption.as_ref())
        .and_then(|a| a.scan_requested_identity.as_deref());

    // Retention gate inputs (adoption inv. 8), from the SAME pre-prune `backups`
    // slice the retention pass just evaluated. That pre-prune evaluation matches
    // what the next retention pass will decide because `select_kept` is
    // time-invariant (buckets derive purely from end times), removing a non-kept
    // row never changes any other row's bucket outcome, and equal-end_time ties
    // break by id — with candidate views carrying the future adopted CR name, so
    // gate-time and next-pass tie-breaks are bit-identical. (Multi-repo note:
    // the gate simulates GFS flat over the policy's whole child set — a
    // conservative approximation of the per-(source, repo) buckets; the
    // per-repo gate refinement rides M10's per-repo status wire.)
    let own_views: Vec<SnapshotRetentionView> = backups.iter().filter_map(retention_view).collect();
    let gate = crate::adoption::AdoptionRetentionGate {
        retention: config.spec.retention.as_ref(),
        deletion_policy: crate::adoption::effective_deletion_policy(config),
        own_views: &own_views,
        policy_name: name,
    };

    // A single token for this pass: stamped on the repository AND recorded in
    // `status.adoption` so the two agree.
    let now = Utc::now().to_rfc3339();
    let multi = policy_is_multi;
    let mut outcomes: Vec<AdoptionOutcome> = Vec::new();
    for t in targets.iter().copied() {
        if let Some(outcome) = adoption_pass_for_target(
            ctx,
            config,
            namespace,
            name,
            t,
            AdoptionShared {
                own_ids: &own_ids,
                has_history,
                scan_requested_identity,
                gate: &gate,
                now: &now,
                multi,
            },
        )
        .await?
        {
            outcomes.push(outcome);
        }
    }
    // No target passed the adoption gates (Ignore, or no resolvable identity):
    // nothing ran, nothing to record — preserves the pre-#368 early return.
    if outcomes.is_empty() {
        return Ok(None);
    }
    let adopted = outcomes.iter().map(|o| o.adopted).sum::<u64>();
    let any_scan = outcomes.iter().any(|o| o.requested_scan);
    let identity_str = outcomes
        .iter()
        .rev()
        .find(|o| o.requested_scan)
        .or(outcomes.last())
        .map(|o| o.identity.clone())
        .unwrap_or_default();
    let plan_skipped = outcomes.iter().map(|o| o.skipped_by_retention).sum::<u64>();
    // Scan outcome, summed across the ready targets of THIS pass (a multi-repo
    // policy reports one figure over its whole fleet, per the field contract).
    // Saturating: the counts are inventory, and a wrapped total would be a lie.
    let scan_matched = outcomes
        .iter()
        .fold(0u32, |acc, o| acc.saturating_add(o.identity_matched));
    let scan_unmatched = outcomes
        .iter()
        .fold(0u32, |acc, o| acc.saturating_add(o.unmatched));

    // 7b. Retention-gate observability (adoption inv. 8). Transition-gated: the
    //     event and the status write fire when the withheld COUNT changes, so a
    //     steady fully-withheld state publishes once and then stays byte-silent
    //     (status-churn rule).
    let prior_skipped = u64::from(
        config
            .status
            .as_ref()
            .and_then(|s| s.adoption.as_ref())
            .and_then(|a| a.skipped_by_retention)
            .unwrap_or(0),
    );
    let skipped_changed = plan_skipped != prior_skipped;
    // Same transition gate for the scan counts: they only move when the catalog
    // moves, so a changed count is a real event and cannot self-trigger a
    // reconcile loop (`io::patch_status_if_changed` no-ops an identical patch).
    let prior_adoption = config.status.as_ref().and_then(|s| s.adoption.as_ref());
    let scan_counts_changed = prior_adoption.and_then(|a| a.last_scan_matched)
        != Some(scan_matched)
        || prior_adoption.and_then(|a| a.last_scan_unmatched) != Some(scan_unmatched);
    if plan_skipped > 0 {
        tracing::debug!(
            policy = %name,
            skipped = plan_skipped,
            identity = %identity_str,
            "adoption skipped: retention would prune these snapshots"
        );
        if skipped_changed {
            io::publish_normal_event(
                ctx,
                config,
                crate::consts::ADOPTION_SKIPPED_BY_RETENTION_REASON,
                crate::consts::REVIEW_RETENTION_ACTION,
                &crate::adoption::adoption_skipped_event_message(plan_skipped, &identity_str),
            )
            .await;
        }
    }

    // 8. `status.adoption` summary (guarded, prior-carrying — only touched when
    //    there is activity, so a steady-state pass writes nothing).
    if adopted > 0 || any_scan || skipped_changed || scan_counts_changed {
        write_adoption_status(
            api,
            name,
            current,
            config,
            AdoptionStatusWrite {
                adopted,
                request_scan: any_scan,
                skipped_by_retention: plan_skipped,
                scan_matched,
                scan_unmatched,
                now: &now,
                identity: &identity_str,
            },
        )
        .await?;
        return Ok(Some(std::time::Duration::from_secs(30)));
    }
    Ok(None)
}

/// One pass's inputs to [`write_adoption_status`] — one struct so the writer
/// stays under the argument lint and a new recorded fact cannot be threaded to
/// only some call sites.
struct AdoptionStatusWrite<'a> {
    adopted: u64,
    request_scan: bool,
    skipped_by_retention: u64,
    /// Summed over the pass's targets, pre-own-id/retention filters.
    scan_matched: u32,
    scan_unmatched: u32,
    now: &'a str,
    identity: &'a str,
}

/// Merge-patch `status.adoption` with the pass's summary, carrying prior values
/// forward for the fields this pass did not touch so [`io::patch_status_if_changed`]
/// stays a no-op in steady state.
async fn write_adoption_status(
    api: &Api<SnapshotPolicy>,
    name: &str,
    current: Option<&serde_json::Value>,
    config: &SnapshotPolicy,
    pass: AdoptionStatusWrite<'_>,
) -> Result<()> {
    use kopiur_api::snapshot_policy::AdoptionSummary;
    let AdoptionStatusWrite {
        adopted,
        request_scan,
        skipped_by_retention,
        scan_matched,
        scan_unmatched,
        now,
        identity,
    } = pass;
    let prior = config.status.as_ref().and_then(|s| s.adoption.as_ref());
    let prior_total = prior.and_then(|a| a.total_adopted).unwrap_or(0);
    let summary = AdoptionSummary {
        // The CURRENT pass's gate outcome, not prior-carried: this is a live
        // gauge of how many matching rows are deliberately left discovered.
        skipped_by_retention: Some(u32::try_from(skipped_by_retention).unwrap_or(u32::MAX)),
        last_adoption_at: if adopted > 0 {
            Some(now.to_string())
        } else {
            prior.and_then(|a| a.last_adoption_at.clone())
        },
        last_adopted_count: if adopted > 0 {
            Some(adopted as u32)
        } else {
            prior.and_then(|a| a.last_adopted_count)
        },
        total_adopted: Some(prior_total + adopted),
        // Also the CURRENT pass's observation, never prior-carried: a stale
        // count read as live inventory would be worse than none. `0`/`0` is a
        // real answer (empty catalog), which is why it is stamped, not elided.
        last_scan_matched: Some(scan_matched),
        last_scan_unmatched: Some(scan_unmatched),
        scan_requested_at: if request_scan {
            Some(now.to_string())
        } else {
            prior.and_then(|a| a.scan_requested_at.clone())
        },
        scan_requested_identity: if request_scan {
            Some(identity.to_string())
        } else {
            prior.and_then(|a| a.scan_requested_identity.clone())
        },
    };
    io::patch_status_if_changed(
        api,
        name,
        current,
        serde_json::json!({ "adoption": summary }),
    )
    .await?;
    Ok(())
}
