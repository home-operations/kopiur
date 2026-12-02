//! The action route handlers. Every one creates or stamps exactly what the
//! request names, as the caller, and returns a receipt.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use chrono::Utc;

use kube::api::{Api, DeleteParams};

use kopiur_api::common::RepositoryKind;
use kopiur_api::{Snapshot, SnapshotPolicy};
use kopiur_ops::actions::catalog;
use kopiur_ops::actions::restore::{build_restore, create_restore};
use kopiur_ops::actions::snapshot::{SnapshotNowRequest, create_snapshots, plan_snapshots};
use kopiur_ops::classify_kube;
use kopiur_ops::maintenance::{self};
use kopiur_ops::replication::{self};
use kopiur_ops::suspend::{self, SuspendableKind};

use kopiur_ui_model::requests::{
    MaintenanceRunBody, ReplicationRunBody, RestoreBody, ScanCatalogBody, SnapshotNowBody,
    SuspendBody,
};
use kopiur_ui_model::views::ActionReceipt;

use crate::AppState;
use crate::api::ops_ctx_in;
use crate::api::problem::ApiError;
use crate::auth::CurrentIdentity;

use super::ApiJson;
use super::receipts::{created_ref, deletion_hold_note, not_found, requested, suspend_note};
use super::restore_mapping::restore_request;
use super::targets::{
    action_namespace, maintenance_target, manual_run_mode, replication_kind,
    replication_kind_label, repository_kind, require_namespace, suspendable_kind,
};

/// `POST /actions/snapshot-now` — run a `SnapshotPolicy` right now.
///
/// The policy is read LIVE through the caller's impersonated client — never the
/// reflector cache, see the module header — and handed to the shared planner,
/// which mints the same fan-out cells a `SnapshotSchedule` slot would. `201` with
/// every `Snapshot` created; plural, because a `pvcSelector` or multi-repository
/// policy fans out.
pub(super) async fn snapshot_now(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    ApiJson(body): ApiJson<SnapshotNowBody>,
) -> Result<(StatusCode, axum::Json<ActionReceipt>), ApiError> {
    let namespace = require_namespace("SnapshotPolicy", &body.namespace)?;
    let ctx = ops_ctx_in(&app, &id, namespace)?;

    // Live, through the caller's own client — never `app.source`. See the
    // module header: this object decides how many Snapshots get created and
    // against which repositories, so a reflector's watch lag here would create
    // the wrong backups rather than misrender a page.
    let policy: SnapshotPolicy = Api::<SnapshotPolicy>::namespaced(ctx.client.clone(), namespace)
        .get_opt(&body.policy)
        .await
        .map_err(|e| {
            classify_kube(
                "get",
                "SnapshotPolicy",
                "snapshotpolicies",
                Some(namespace),
                Some(&body.policy),
                e,
            )
        })?
        .ok_or_else(|| {
            not_found(
                "SnapshotPolicy",
                "snapshotpolicies",
                namespace,
                &body.policy,
            )
        })?;

    let request = SnapshotNowRequest {
        policy: body.policy.clone(),
        name: body.name.clone(),
        tags: body.tags.clone(),
        // The operator's origin-aware default decides the kopia snapshot's fate
        // when the CR is deleted; the UI does not override it from a form.
        deletion_policy: None,
        pin: body.pin,
        description: body.description.clone(),
        failure_policy: None,
        repository: body.repository.clone(),
    };

    let now = Utc::now();
    let planned = plan_snapshots(&ctx, &request, &policy, namespace, now).await?;
    let created = create_snapshots(&ctx, namespace, &planned).await?;

    Ok((
        StatusCode::CREATED,
        axum::Json(ActionReceipt {
            kind: "Snapshot".to_string(),
            created: created
                .iter()
                .map(|s| created_ref(s, namespace))
                .collect::<Result<Vec<_>, _>>()?,
            requested_at: None,
            note: None,
        }),
    ))
}

/// `POST /actions/restore` — create a `Restore`.
///
/// `201` with the created object's reference. Nothing is restored yet: the
/// operator resolves the source and runs the mover Job, and the SPA follows
/// `status.phase` from there.
pub(super) async fn restore(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    ApiJson(body): ApiJson<RestoreBody>,
) -> Result<(StatusCode, axum::Json<ActionReceipt>), ApiError> {
    let namespace = require_namespace("Restore", &body.namespace)?;
    let ctx = ops_ctx_in(&app, &id, namespace)?;
    let request = restore_request(&body)?;
    let built = build_restore(&request, namespace, Utc::now());
    let created = create_restore(&ctx, namespace, built).await?;

    Ok((
        StatusCode::CREATED,
        axum::Json(ActionReceipt {
            kind: "Restore".to_string(),
            created: vec![created_ref(&created, namespace)?],
            requested_at: None,
            note: None,
        }),
    ))
}

/// `DELETE /snapshots/{namespace}/{name}` — delete a `Snapshot` CR.
///
/// Background propagation, because the kopia manifest's fate is decided by the
/// CR's finalizer and `deletionPolicy`, not by the apiserver's cascade — waiting
/// on foreground deletion would hold the request open for a mover Job.
///
/// `202`, never `204`: the object usually still exists when this returns. It is
/// re-read once for exactly that reason — a `Snapshot` held by the repository's
/// mass-deletion breaker keeps its [`DELETION_HELD_CONDITION`], and a UI that
/// reported a bare success there would tell the caller a backup was deleted while
/// the breaker was still holding it.
///
/// # `note` is a courtesy, not an answer — the SPA must watch the object
///
/// The re-read races the controller and usually loses. `DeletionHeld` is stamped
/// by a *later* reconcile, once the batched deleter has seen the
/// `deletionTimestamp`, so on a first DELETE the condition cannot be there yet
/// and this note will be absent. It fires mainly on a repeat DELETE of an
/// already-deleting object.
///
/// So: an ABSENT note means nothing at all. It does not mean the snapshot is
/// unheld, and a `202` here is not a statement that the kopia snapshot will be
/// deleted. Whoever renders this must follow the `Snapshot`'s own conditions for
/// the real answer and must not treat the receipt as authoritative for
/// `DeletionHeld`. A present note is trustworthy; its absence is not evidence.
///
/// [`DELETION_HELD_CONDITION`]: kopiur_api::consts::DELETION_HELD_CONDITION
pub(super) async fn delete_snapshot(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    Path((namespace, name)): Path<(String, String)>,
) -> Result<(StatusCode, axum::Json<ActionReceipt>), ApiError> {
    // The path parameter gets the same guard as every body namespace: a route
    // match is not a promise that the segment is non-empty.
    let namespace = require_namespace("Snapshot", &namespace)?;
    let ctx = ops_ctx_in(&app, &id, namespace)?;
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);

    api.delete(&name, &DeleteParams::background())
        .await
        .map_err(|e| {
            classify_kube(
                "delete",
                "Snapshot",
                "snapshots",
                Some(namespace),
                Some(&name),
                e,
            )
        })?;

    Ok((
        StatusCode::ACCEPTED,
        axum::Json(ActionReceipt {
            kind: "Snapshot".to_string(),
            created: Vec::new(),
            requested_at: None,
            note: deletion_hold_note(&api, &name).await,
        }),
    ))
}

/// `POST /actions/suspend` — flip one object's `spec.suspend`.
///
/// `200`, not `202`: the flip is the whole action and it is complete when the
/// patch returns. The value is explicit rather than a toggle, so two people
/// clicking at once converge instead of undoing each other, and asking for the
/// value already in place writes nothing at all.
pub(super) async fn set_suspended(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    ApiJson(body): ApiJson<SuspendBody>,
) -> Result<axum::Json<ActionReceipt>, ApiError> {
    let kind = suspendable_kind(&body.kind)?;
    let meta = suspend::kind_meta(kind);
    let namespace = action_namespace(
        kind != SuspendableKind::ClusterRepository,
        meta.kind,
        body.namespace.as_deref(),
    )?;

    // A cluster-scoped flip never reads the context namespace (`kopiur_ops` takes
    // the `Api::all` path for it), so the empty string here is unused rather than
    // a namespace that could be looked up.
    let ctx = ops_ctx_in(&app, &id, namespace.as_deref().unwrap_or_default())?;
    let report =
        suspend::set_suspended(&ctx, kind, namespace.as_deref(), &body.name, body.suspend).await?;

    Ok(axum::Json(ActionReceipt {
        kind: report.kind.to_string(),
        created: Vec::new(),
        requested_at: None,
        note: Some(suspend_note(&report)),
    }))
}

/// `POST /actions/maintenance-run` — ask for a maintenance run now.
///
/// `202`: this stamps the run-request annotation the `Maintenance` reconciler
/// honors, and the returned `requestedAt` is the token `status.manualRun` echoes
/// back — the SPA matches on it so a previous run's outcome cannot be mistaken
/// for this one's.
pub(super) async fn maintenance_run(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    ApiJson(body): ApiJson<MaintenanceRunBody>,
) -> Result<(StatusCode, axum::Json<ActionReceipt>), ApiError> {
    let target = maintenance_target(&body)?;
    let mode = manual_run_mode(&body.mode)?;
    let namespace = require_namespace("Maintenance", &body.namespace)?;
    let ctx = ops_ctx_in(&app, &id, namespace)?;

    let resolved = maintenance::resolve(&ctx, &target).await?;
    let requested_at =
        maintenance::request_run(&ctx, &resolved.maintenance, mode, Utc::now()).await?;

    // A namespace-only search may have missed another covering Maintenance;
    // the receipt note is how the console tells the caller.
    Ok((
        StatusCode::ACCEPTED,
        axum::Json(requested(
            "Maintenance",
            requested_at,
            resolved.search.incomplete_warning(),
        )),
    ))
}

/// `POST /actions/replication-run` — ask for a replication run now.
///
/// `kind` is optional and detection is the default, because a caller who knows a
/// name usually does not care which of the two CRDs holds it. Detection reads
/// both kinds and refuses when one name exists in both rather than guessing which
/// replication to fire — and `kind` is how the caller answers that refusal, which
/// is why the remediation on `OpsError::AmbiguousTarget` names this field.
pub(super) async fn replication_run(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    ApiJson(body): ApiJson<ReplicationRunBody>,
) -> Result<(StatusCode, axum::Json<ActionReceipt>), ApiError> {
    let stated = body.kind.as_deref().map(replication_kind).transpose()?;
    let namespace = require_namespace("replication resources", &body.namespace)?;
    let ctx = ops_ctx_in(&app, &id, namespace)?;

    let kind = match stated {
        Some(kind) => kind,
        None => replication::detect_kind(&ctx, &body.name).await?,
    };
    let requested_at = replication::request_run_by_kind(&ctx, kind, &body.name, Utc::now()).await?;

    Ok((
        StatusCode::ACCEPTED,
        axum::Json(requested(replication_kind_label(kind), requested_at, None)),
    ))
}

/// `POST /actions/scan-catalog` — re-materialize a repository's discovered
/// snapshots now.
///
/// `202` with the scan token that was stamped. The token is second-precision, so
/// a burst of clicks collapses onto one honored scan rather than starting a
/// bootstrap Job per click.
pub(super) async fn scan_catalog(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    ApiJson(body): ApiJson<ScanCatalogBody>,
) -> Result<(StatusCode, axum::Json<ActionReceipt>), ApiError> {
    let kind = repository_kind(&body.kind)?;
    let namespace = action_namespace(
        kind == RepositoryKind::Repository,
        kind.kind_str(),
        body.namespace.as_deref(),
    )?;

    // As in `set_suspended`: the ClusterRepository path is `Api::all`, so the
    // context namespace is never consulted for it.
    let ctx = ops_ctx_in(&app, &id, namespace.as_deref().unwrap_or_default())?;
    let token =
        catalog::request_scan(&ctx, kind, namespace.as_deref(), &body.name, Utc::now()).await?;

    Ok((
        StatusCode::ACCEPTED,
        axum::Json(requested(kind.kind_str(), token, None)),
    ))
}
