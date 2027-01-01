//! Materializing discovered rows: create the `Snapshot` CRs, and backfill the
//! recorded `kopiur-meta` metadata onto rows written before it existed.

use std::collections::BTreeMap;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kube::ResourceExt;
use kube::api::Api;

use kopiur_api::repository::RepositoryRoute;
use kopiur_api::{Origin, Snapshot};
use kopiur_kopia::SnapshotListEntry;

use crate::consts::{ORIGIN_LABEL, REPOSITORY_UID_LABEL, SNAPSHOT_ID_LABEL};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;

use super::{CatalogPlan, PlacementDecision, PlacementHost, PlacementPass, ScanOutcome};

/// The create half of [`scan`](super::scan): materialize every planned entry, placement-
/// routed, with the `kopiur-meta` decode aggregate-counted and per-entry 4xx
/// rejections SKIPPED (one bad entry used to re-wedge every pass at the `?`).
/// Non-4xx errors still abort — the whole pass would fail anyway and a retry
/// can genuinely fix them.
#[allow(clippy::too_many_arguments)]
pub(super) async fn create_discovered_rows(
    ctx: &Context,
    route: &RepositoryRoute,
    owner_ref: &OwnerReference,
    repo_name: &str,
    repo_uid: &str,
    plan: &CatalogPlan<'_>,
    pass: &PlacementPass,
    outcome: &mut ScanOutcome,
) -> Result<()> {
    for entry in &plan.create {
        let host = PlacementHost::of_entry(route, entry);
        let target_ns = match pass.decisions.get(&host) {
            Some(PlacementDecision::Place(ns)) => ns.clone(),
            Some(PlacementDecision::Unplaced) | None => {
                outcome.unplaced_hosts.insert(host.name().to_string());
                continue;
            }
            // Excluded from `plan.create` via `foreign_ignored_ids`; this arm
            // is defensive (never actually reached).
            Some(PlacementDecision::ForeignIgnored) => continue,
        };
        let recorded = decode_recorded_counted(entry, outcome);
        match materialize_discovered(
            ctx,
            owner_ref,
            &target_ns,
            repo_name,
            repo_uid,
            entry,
            recorded.as_ref(),
        )
        .await
        {
            Ok(()) => outcome.created += 1,
            Err(e) => {
                let Some(code) = entry_rejection_code(&e) else {
                    return Err(e);
                };
                outcome.create_failed += 1;
                if outcome.create_failed == 1 {
                    tracing::warn!(
                        repo = repo_name,
                        namespace = %target_ns,
                        entry = %entry.id,
                        code,
                        reason = %e,
                        "API server rejected a discovered snapshot; skipping it (only the first is \
                         logged; see the scan summary for the total)"
                    );
                }
            }
        }
    }
    Ok(())
}

/// The HTTP code of a discovered row's CREATE that the apiserver refused as
/// THIS entry's problem (any 4xx: a schema-invalid name/field), so the scan
/// skips it instead of wedging on one bad entry; `None` for anything else.
/// Reads [`Error::api_code`], not a bare `Error::Kube(Api)` match:
/// `io::apply` reports a 422/413 as [`Error::ChildRejected`] (#887), which is
/// exactly this case. **Pure.**
pub(super) fn entry_rejection_code(e: &Error) -> Option<u16> {
    e.api_code().filter(|code| (400..500).contains(code))
}

/// The backfill half of [`scan`](super::scan): an already-materialized (or pre-feature
/// produced) CR whose kopia snapshot NOW shows decodable `kopiur-meta` gains
/// `status.recorded` (+ description) via a targeted patch ([`backfill_patch`])
/// — issued ONLY while absent, so the steady state plans no write (no status
/// churn, and these patches never touch the conditions array). Matched by
/// `status.snapshot.kopiaSnapshotID`, which covers discovered AND produced
/// rows. Returns the count of failed patches (opportunistic: a rejected
/// backfill never wedges the scan).
pub(super) async fn backfill_recorded_meta(
    ctx: &Context,
    repo_name: &str,
    listing: &[SnapshotListEntry],
    all_snapshots: &[Snapshot],
    outcome: &mut ScanOutcome,
) -> i64 {
    let mut by_kopia_id: BTreeMap<&str, Vec<&Snapshot>> = BTreeMap::new();
    for s in all_snapshots {
        // Never patch a row that is already being deleted.
        if s.metadata.deletion_timestamp.is_some() {
            continue;
        }
        if let Some(id) = s
            .status
            .as_ref()
            .and_then(|st| st.snapshot.as_ref())
            .map(|i| i.kopia_snapshot_id.as_str())
            .filter(|id| !id.is_empty())
        {
            by_kopia_id.entry(id).or_default().push(s);
        }
    }
    let mut backfill_failed: i64 = 0;
    for entry in listing {
        let Some(crs) = by_kopia_id.get(entry.id.as_str()) else {
            continue;
        };
        if crs
            .iter()
            .all(|s| s.status.as_ref().is_none_or(|st| st.recorded.is_some()))
        {
            continue; // steady state: nothing lacks `recorded`.
        }
        if decode_recorded_counted(entry, outcome).is_none() {
            continue;
        }
        for cr in crs {
            let Some(patch) = backfill_patch(entry, cr) else {
                continue;
            };
            let ns = cr.namespace().unwrap_or_default();
            let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), &ns);
            match io::patch_status(&api, &cr.name_any(), patch).await {
                Ok(()) => outcome.backfilled += 1,
                Err(e) => {
                    backfill_failed += 1;
                    if backfill_failed == 1 {
                        tracing::warn!(
                            repo = repo_name,
                            snapshot = %cr.name_any(),
                            namespace = %ns,
                            error = %e,
                            "could not backfill recorded metadata; skipping (only the first failure is \
                             logged; see the scan summary for the total)"
                        );
                    }
                }
            }
        }
    }
    backfill_failed
}

/// Decode an entry's recorded mover identity with the decode problems
/// aggregate-counted on `outcome` — never per-entry logged, because the tag
/// value is foreign-writer-controlled. Shared by the create and backfill loops
/// so the counting rule cannot fork.
fn decode_recorded_counted(
    entry: &SnapshotListEntry,
    outcome: &mut ScanOutcome,
) -> Option<kopiur_api::RecordedSnapshotMeta> {
    match recorded_from_entry(entry) {
        kopiur_api::MetaTagDecode::Decoded(meta) => Some(meta),
        kopiur_api::MetaTagDecode::Absent => None,
        kopiur_api::MetaTagDecode::UnsupportedSchema { .. } => {
            outcome.meta_unsupported += 1;
            None
        }
        kopiur_api::MetaTagDecode::Malformed { .. } => {
            outcome.meta_malformed += 1;
            None
        }
    }
}

/// Decode the `kopiur-meta` tag off one listing entry — the single funnel for
/// BOTH wires: an in-process listing's entries carry the raw manifest keys
/// (`tag:kopiur-meta`), while bootstrap-result entries were normalized by the
/// mover to the bare key with the raw user tags cleared
/// (`kopiur_mover::bootstrap::slim_catalog_entry`). [`kopiur_api::decode_meta_tag`]
/// accepts both key shapes, so neither wire needs its own decode path.
pub fn recorded_from_entry(entry: &SnapshotListEntry) -> kopiur_api::MetaTagDecode {
    kopiur_api::decode_meta_tag(&entry.tags)
}

/// Byte cap on the kopia description copied onto a `Snapshot` CR (char-boundary-safe;
/// also in the CRD field doc): the mover's wire cap, one value for both. Foreign-writer
/// data — a multi-MB value must never 4xx the CR write.
pub const DESCRIPTION_CAP_BYTES: usize = kopiur_mover::bootstrap::DESCRIPTION_WIRE_CAP_BYTES;

/// The (capped) description a listing entry contributes to a CR, `None` when empty.
pub(super) fn entry_description(entry: &SnapshotListEntry) -> Option<String> {
    (!entry.description.is_empty()).then(|| {
        kopiur_api::recorded::truncate_utf8(&entry.description, DESCRIPTION_CAP_BYTES).to_string()
    })
}

/// The targeted status patch backfilling `recorded` (+ `snapshot.description`)
/// onto an existing CR for `entry`, or `None` when nothing should be written.
/// Pure. The contract that keeps this safe to run every scan:
///
/// - the CR must MATCH the entry (`status.snapshot.kopiaSnapshotID == entry.id`);
/// - `recorded` is written ONLY while absent (idempotent — the steady state
///   plans no write, so there is no status churn);
/// - description is added only when the CR lacks one and the entry has one
///   (capped, [`DESCRIPTION_CAP_BYTES`]);
/// - the patch touches ONLY these fields — in particular never the conditions
///   array, which a concurrent writer could otherwise clobber.
pub fn backfill_patch(entry: &SnapshotListEntry, cr: &Snapshot) -> Option<serde_json::Value> {
    let status = cr.status.as_ref()?;
    let info = status.snapshot.as_ref()?;
    if info.kopia_snapshot_id != entry.id {
        return None;
    }
    if status.recorded.is_some() {
        return None;
    }
    let kopiur_api::MetaTagDecode::Decoded(meta) = recorded_from_entry(entry) else {
        return None;
    };
    let mut patch = serde_json::json!({ "recorded": meta });
    if info.description.is_none()
        && let Some(d) = entry_description(entry)
    {
        patch["snapshot"] = serde_json::json!({ "description": d });
    }
    Some(patch)
}

/// Create one `origin: discovered` `Snapshot` CR for a listing entry.
/// `deletionPolicy` is FORCED to `Retain` (the operator never deletes a
/// discovered snapshot, §4.5); identity, timing, and size come from the kopia
/// listing so `kubectl kopiur snapshots list` shows real data for foreign rows.
/// `recorded` is the caller-decoded `kopiur-meta` metadata (decoded once in
/// [`scan`](super::scan), where UnsupportedSchema/Malformed are aggregate-counted);
/// the entry's description is copied capped ([`DESCRIPTION_CAP_BYTES`]).
async fn materialize_discovered(
    ctx: &Context,
    owner: &OwnerReference,
    namespace: &str,
    repo_name: &str,
    repo_uid: &str,
    entry: &SnapshotListEntry,
    recorded: Option<&kopiur_api::RecordedSnapshotMeta>,
) -> Result<()> {
    let backup = discovered_snapshot(owner, namespace, repo_name, repo_uid, entry, recorded);
    let cr_name = backup.name_any();
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);
    // Create the CR; the discovered status is then PATCHed onto the subresource.
    match io::apply(&api, &cr_name, &backup).await {
        Ok(_) => {}
        Err(Error::Kube(kube::Error::Api(ae))) if ae.code == 409 => return Ok(()),
        Err(e) => return Err(e),
    }
    io::patch_status(
        &api,
        &cr_name,
        serde_json::to_value(backup.status.unwrap_or_default())?,
    )
    .await?;
    Ok(())
}

/// The `origin: discovered` `Snapshot` CR (spec, labels, status) that
/// [`materialize_discovered`] writes for `entry`. Pure, so the row [`rows_for`](super::rows_for)
/// later reads back from it can be tested against the entry it came from.
pub(super) fn discovered_snapshot(
    owner: &OwnerReference,
    namespace: &str,
    repo_name: &str,
    repo_uid: &str,
    entry: &SnapshotListEntry,
    recorded: Option<&kopiur_api::RecordedSnapshotMeta>,
) -> Snapshot {
    use kopiur_api::SnapshotPhase;
    use kopiur_api::common::DeletionPolicy;
    use kopiur_api::snapshot::{
        SnapshotInfo, SnapshotSpec, SnapshotStats, SnapshotStatus, SnapshotTiming,
    };

    // CR name: stable from the (short) snapshot id, namespaced under the repo.
    let short = entry.id.chars().take(16).collect::<String>();
    let cr_name = format!("{repo_name}-disc-{short}");

    let mut labels = BTreeMap::new();
    labels.insert(ORIGIN_LABEL.into(), Origin::Discovered.label_value().into());
    labels.insert(REPOSITORY_UID_LABEL.to_string(), repo_uid.to_string());
    labels.insert(SNAPSHOT_ID_LABEL.to_string(), entry.id.clone());

    let mut backup = Snapshot::new(
        &cr_name,
        SnapshotSpec {
            repository: None,
            source: None,
            policy_ref: None,
            tags: None,
            failure_policy: None,
            // Forced Retain for discovered (webhook would reject otherwise).
            deletion_policy: Some(DeletionPolicy::Retain),
            // Discovered snapshots have no owning schedule; the webhook rejects
            // this field being set at all for origin: discovered.
            on_schedule_delete: None,
            // Discovered snapshots are not pinned by the operator.
            pin: false,
            mover: None,
            // Discovered snapshots never carry a templated description (out
            // of scope for M4 — description is per-invocation only).
            description: None,
        },
    );
    backup.metadata = io::child_meta(&cr_name, namespace, labels, Some(owner.clone()));
    backup.status = Some(SnapshotStatus {
        phase: Some(SnapshotPhase::Discovered),
        origin: Some(Origin::Discovered),
        snapshot: Some(SnapshotInfo {
            kopia_snapshot_id: entry.id.clone(),
            identity: kopiur_mover::resolve::resolved_identity_of(&entry.source),
            description: entry_description(entry),
        }),
        timing: Some(SnapshotTiming {
            start_time: Some(entry.start_time.to_rfc3339()),
            end_time: Some(entry.end_time.to_rfc3339()),
            duration_seconds: Some((entry.end_time - entry.start_time).num_seconds()),
        }),
        stats: Some(SnapshotStats {
            size_bytes: i64::try_from(entry.stats.total_size).ok(),
            ..Default::default()
        }),
        recorded: recorded.cloned(),
        ..Default::default()
    });
    backup
}
