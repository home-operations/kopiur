//! Executing auto-adoption: enumerate a repository's discovered candidates,
//! derive this policy's own kopia ids / history, and adopt each planned
//! candidate (create the adopted row → ensure its status → delete the
//! discovered row), every step idempotent and 404/409-tolerant.

use kube::api::{DeleteParams, ListParams, PostParams};
use kube::{Api, ResourceExt};

use kopiur_api::common::RepositoryRef;
use kopiur_api::{Origin, Snapshot, SnapshotPolicy};

use super::retention_view;
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;

/// This repository's discovered rows, install-scope-wide (inv. 1), selected by
/// `origin: discovered` + the repository UID, distilled into
/// [`crate::adoption::AdoptionCandidate`]s.
///
/// Served from the Snapshot reflector store when it is published AND synced
/// (#382 M3 — this was the 7.7MB full-object LIST per repo target per
/// reconcile), else via today's live label-selector LIST (R2: a cold store is
/// never read as "no candidates"). The store covers the same install watch
/// scope as `scoped_api`, and — unlike the namespaced populations — this
/// filter is deliberately NOT namespace-scoped: discovered rows are matched
/// across every namespace the operator watches, exactly like the live LIST.
/// Both label checks (and the terminating/status gates) live in the pure
/// [`crate::adoption::adoption_candidates`], which BORROWS the store rows so
/// full objects are never wholesale-cloned (C8). Every adopt-create is
/// live-verified afterwards ([`execute_adoptions`], C6).
pub(super) async fn list_adoption_candidates(
    ctx: &Context,
    repo_uid: &str,
) -> Result<Vec<crate::adoption::AdoptionCandidate>> {
    if let Some(store) = ctx.synced_snapshot_store() {
        let rows = store.state();
        return Ok(crate::adoption::adoption_candidates(
            repo_uid,
            rows.iter().map(std::sync::Arc::as_ref),
        ));
    }
    let api: Api<Snapshot> = crate::controllers::scoped_api(&ctx.client, &ctx.watch_scope);
    let lp = ListParams::default().labels(&format!(
        "{}={},{}={repo_uid}",
        crate::consts::ORIGIN_LABEL,
        Origin::Discovered.label_value(),
        crate::consts::REPOSITORY_UID_LABEL,
    ));
    let rows = api.list(&lp).await?.items;
    Ok(crate::adoption::adoption_candidates(repo_uid, &rows))
}

/// **Pure.** From this policy's `CONFIG_LABEL` children: the set of kopia ids
/// they already carry (so an adopted row is never re-adopted), and whether the
/// policy has any HISTORY — a retention-visible (`Succeeded`) row or an already-
/// `Adopted` row. "No history" is what lets a brand-new / recreated policy ask
/// for exactly one on-demand scan.
pub(super) fn own_snapshot_ids_and_history(
    backups: &[Snapshot],
) -> (std::collections::BTreeSet<String>, bool) {
    let mut ids = std::collections::BTreeSet::new();
    let mut has_history = false;
    for b in backups {
        if let Some(info) = b
            .status
            .as_ref()
            .and_then(|s| s.snapshot.as_ref())
            .filter(|i| !i.kopia_snapshot_id.is_empty())
        {
            ids.insert(info.kopia_snapshot_id.clone());
        }
        // The `Adopted` arm requires the SAME controller-written provenance
        // (`status.snapshot`) as `retention_view` — a forged bare `origin: adopted`
        // label with no status must NOT count as history, or it would suppress a
        // recreated policy's one on-demand scan. (`retention_view` already requires
        // provenance, so a genuine adopted row that has converged to `Succeeded` is
        // caught by the first arm; this arm additionally counts an interim
        // controller-written adopted row before its phase pins.)
        let adopted_with_provenance = crate::snapshot::resolve_origin(b) == Some(Origin::Adopted)
            && b.status
                .as_ref()
                .and_then(|s| s.snapshot.as_ref())
                .is_some();
        if retention_view(b).is_some() || adopted_with_provenance {
            has_history = true;
        }
    }
    (ids, has_history)
}

/// Execute the planned adoptions in order, returning how many succeeded. Each is
/// idempotent and 404/409-tolerant ([`adopt_one`]), so a crash mid-pass re-runs
/// safely next reconcile.
pub(super) async fn execute_adoptions(
    ctx: &Context,
    config: &SnapshotPolicy,
    namespace: &str,
    repo_uid: &str,
    repo_ref: &RepositoryRef,
    adopt: &[crate::adoption::AdoptionCandidate],
) -> Result<u64> {
    let mut count = 0u64;
    for candidate in adopt {
        // #382 C6: the candidate may come from the reflector store — live-verify
        // the discovered row still exists (and is not mid-finalizer) in ITS OWN
        // namespace before creating the adopted row. A vanished candidate must
        // not become a phantom restore point that later displaces a real one in
        // GFS math; a terminating one is already being expired and must not be
        // re-created under a new identity.
        let discovered_api: Api<Snapshot> =
            Api::namespaced(ctx.client.clone(), &candidate.namespace);
        if !io::confirm_row_live(&discovered_api, &candidate.name).await? {
            continue;
        }
        adopt_one(ctx, config, namespace, repo_uid, repo_ref, candidate).await?;
        count += 1;
    }
    Ok(count)
}

/// **Pure.** Whether the object found at the adopted row's name on a create-409
/// is really THIS candidate's adopted row (a prior wave that crashed before the
/// status patch), and not a name-collision STRANGER. Requires the matching
/// `SNAPSHOT_ID_LABEL` AND a catalog origin label (`adopted`/`discovered`). On a
/// mismatch [`adopt_one`] skips the status patch (and the discovered-row delete)
/// rather than clobber a stranger's status.
pub(super) fn adopted_row_matches_candidate(existing: &Snapshot, snapshot_id: &str) -> bool {
    let labels = existing.labels();
    let id_matches = labels
        .get(crate::consts::SNAPSHOT_ID_LABEL)
        .map(String::as_str)
        == Some(snapshot_id);
    let origin = labels.get(crate::consts::ORIGIN_LABEL).map(String::as_str);
    let origin_is_catalog = origin == Some(Origin::Adopted.label_value())
        || origin == Some(Origin::Discovered.label_value());
    id_matches && origin_is_catalog
}

/// Adopt one discovered row (inv. 4): CREATE the adopted row FIRST in the
/// POLICY's namespace, ENSURE its status, THEN delete the discovered row in ITS
/// OWN namespace. On create-409 (a prior wave already created it) DO NOT
/// early-return — fall through to re-ensure the status so a crash between create
/// and status-patch is healed, but FIRST verify the occupant is really this
/// candidate's adopted row ([`adopted_row_matches_candidate`]): a name-collision
/// stranger must never have its status overwritten. Every step is 404/409-tolerant.
async fn adopt_one(
    ctx: &Context,
    config: &SnapshotPolicy,
    namespace: &str,
    repo_uid: &str,
    repo_ref: &RepositoryRef,
    candidate: &crate::adoption::AdoptionCandidate,
) -> Result<()> {
    let (adopted, status) =
        crate::adoption::build_adopted_snapshot(config, repo_uid, candidate, repo_ref);
    let cr_name = adopted.name_any();
    let policy_api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);

    match policy_api.create(&PostParams::default(), &adopted).await {
        Ok(_) => {}
        // Already exists (a prior wave crashed after create) — verify it is really
        // OUR adopted row before re-ensuring status; do NOT early-return on the
        // happy path.
        Err(kube::Error::Api(ae)) if ae.code == 409 => match policy_api.get_opt(&cr_name).await? {
            Some(existing) if adopted_row_matches_candidate(&existing, &candidate.snapshot_id) => {}
            Some(_) => {
                tracing::warn!(
                    policy = %config.name_any(),
                    adopted = %cr_name,
                    discovered = %candidate.name,
                    "a different Snapshot already uses the adopted name; skipping"
                );
                return Ok(());
            }
            // 409 then vanished (a concurrent delete): nothing to adopt this pass,
            // re-planned on the next reconcile.
            None => return Ok(()),
        },
        Err(e) => return Err(Error::Kube(e)),
    }
    io::patch_status(&policy_api, &cr_name, serde_json::to_value(&status)?).await?;

    // Delete the discovered row in ITS OWN namespace, 404-tolerant.
    let disc_api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), &candidate.namespace);
    io::delete_if_present(&disc_api, &candidate.name, &DeleteParams::default()).await?;
    tracing::info!(
        policy = %config.name_any(),
        adopted = %cr_name,
        discovered = %candidate.name,
        "adopted a discovered snapshot"
    );
    Ok(())
}
