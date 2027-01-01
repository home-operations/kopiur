//! The three route handlers and the policy lookups they share.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use chrono::Utc;

use kopiur_api::{Snapshot, SnapshotPolicy};
use kopiur_ops::snapshots::{LoginRepositories, repositories_to_check};
use kopiur_ui_model::views::{Page, RetentionPlan, SnapshotDetail, SnapshotRow};

use crate::AppState;
use crate::api::login_repositories;
use crate::api::problem::{ApiError, not_found};
use crate::api::snapshot_sort::{parse_sort, sort_rows};
use crate::api::{UiPath, UiQuery, client_for, list_too_large, paginate};
use crate::auth::CurrentIdentity;
use crate::auth::identity::Identity;

use super::plan::{no_governing_policy, not_retention_governed, plan_too_large};
use super::query::parse_query;
use super::{DEFAULT_LIMIT, MAX_LIMIT};
use super::{
    SnapshotQuery, filter_rows, plan_candidate_count, selected_by_policy, view_detail,
    view_retention_plan, view_row,
};

/// `GET /api/v1/snapshots?...`
pub(super) async fn list(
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

    // No sort or filter looks at the identity, so the page is chosen first and only
    // its own rows cost a read of their repository.
    let unworded = LoginRepositories::default();
    let rows = matched.iter().map(|s| view_row(s, &unworded)).collect();
    let mut page = sorted_page(rows, &q)?;

    let by_name: HashMap<(&str, &str), &Snapshot> =
        matched.iter().map(|s| (object_key(s), &**s)).collect();
    let shown: Vec<&Snapshot> = page
        .items
        .iter()
        .filter_map(|row| by_name.get(&(row.namespace.as_str(), row.name.as_str())))
        .copied()
        .collect();
    let wanted = repositories_to_check(shown.iter().copied());
    if !wanted.is_empty() {
        let logins = login_repositories::load(&app.source, &id, &client, &wanted).await;
        page.items = shown.iter().map(|s| view_row(s, &logins)).collect();
    }
    Ok(Json(page))
}

/// What a row and its snapshot have in common.
fn object_key(snap: &Snapshot) -> (&str, &str) {
    let meta = &snap.metadata;
    (
        meta.namespace.as_deref().unwrap_or_default(),
        meta.name.as_deref().unwrap_or_default(),
    )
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
pub(super) async fn detail(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiPath((namespace, name)): UiPath<(String, String)>,
) -> Result<Json<SnapshotDetail>, ApiError> {
    let client = client_for(&app, &id)?;
    let snap = app
        .source
        .get::<Snapshot>(&id, &client, Some(&namespace), &name)
        .await?
        .ok_or_else(|| not_found("Snapshot", Some(&namespace), &name, GONE, "snapshots"))?;

    // Siblings are read in the snapshot's own namespace: a replication copy CR
    // is minted next to the repository it lands in, and the lineage screen shows
    // what this caller can actually navigate to.
    let siblings = app
        .source
        .list::<Snapshot>(&id, &client, Some(&namespace))
        .await?;

    let wanted = repositories_to_check([&*snap]);
    let logins = login_repositories::load(&app.source, &id, &client, &wanted).await;

    let policy = match resolve_policy(&app, &id, &client, &snap, &namespace).await? {
        Some(policy) => policy,
        None => {
            let now = Utc::now();
            return Ok(Json(view_detail(&snap, &siblings, None, &[], now, &logins)));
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
        &logins,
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
pub(super) async fn retention(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiPath((namespace, name)): UiPath<(String, String)>,
) -> Result<Json<RetentionPlan>, ApiError> {
    let client = client_for(&app, &id)?;
    let snap = app
        .source
        .get::<Snapshot>(&id, &client, Some(&namespace), &name)
        .await?
        .ok_or_else(|| not_found("Snapshot", Some(&namespace), &name, GONE, "snapshots"))?;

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

/// Why a snapshot the caller named is not there, for its 404.
const GONE: &str = "It was pruned by retention, deleted, or never existed.";
