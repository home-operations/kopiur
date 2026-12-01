//! The mutating endpoints: snapshot-now, restore, suspend/resume, maintenance
//! run, replication run, catalog scan, and snapshot deletion.
//!
//! Each one builds the same request type the CLI does (`kopiur_ops::actions`) and
//! applies it under the caller's impersonated identity with the
//! [`crate::config::FIELD_MANAGER`] field manager, so a change made in the UI is
//! attributable in `managedFields` and identical to the one `kubectl kopiur`
//! would have made.
//!
//! # What this module is allowed to decide
//!
//! Almost nothing. A handler here does exactly four things: resolve the caller's
//! impersonating client, translate one `kopiur_ui_model::requests` body into the
//! `kopiur_ops` request type, call the shared builder plus the shared IO, and
//! turn the result into an [`ActionReceipt`]. Every decision that could differ
//! between the CLI and the UI — how a `Snapshot` is named, which cells a fan-out
//! mints, what a run-request annotation says — lives in `kopiur_ops` and is
//! shared verbatim. The translation below is therefore mechanical, and its tests
//! assert the mechanics rather than the semantics.
//!
//! # A write-consequential read is never served from the reflector
//!
//! Nothing in this module touches [`crate::cache::Source`]. The read side may
//! answer from the watch-fed reflector — a page rendering a policy one watch-lag
//! stale is a cosmetic problem — but a mutation's *input* is not a view. The
//! `SnapshotPolicy` that `snapshot-now` reads is what decides how many `Snapshot`
//! CRs get created and against which repositories, so it is fetched live through
//! the caller's own impersonated client. Staleness there would not misrender a
//! page; it would create the wrong backups. The rule is absolute rather than
//! per-read so it stays greppable: `actions/` contains zero references to
//! `app.source`.
//!
//! # Why the string fields are parsed here and not in the wire types
//!
//! `SuspendBody::kind`, `MaintenanceRunBody::mode` and `ScanCatalogBody::kind`
//! are `String` on the wire, because `kopiur-ui-model` is the SPA's type source
//! and must not depend on `kopiur-ops`. The closed enums they name live in
//! `kopiur_ops`/`kopiur_api`, so the parse happens at the edge — once, in one
//! table per family, with an exhaustive `match` on the way out and a 400 naming
//! every accepted spelling on the way in. A body that names a kind this build
//! does not know is refused; it never falls through to a default.
//!
//! # The receipts are deliberately thin
//!
//! An action's answer is "we asked, here is what was created or when it was
//! requested" — never the finished outcome. Snapshots, restores, maintenance and
//! replication all run as mover Jobs the operator schedules, so the UI reports
//! the accepted request (`201` for the CRs it created, `202` for the annotations
//! it stamped) and lets the SPA watch the object's status for the rest.

use axum::Router;
use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::StatusCode;
use axum::routing::{delete, post};
use chrono::Utc;

use kube::api::{Api, DeleteParams};

use kopiur_api::common::{RepositoryKind, RepositoryRef};
use kopiur_api::consts::DELETION_HELD_CONDITION;
use kopiur_api::restore::{FromPolicy, IdentitySource, PathSelection, PvcTemplate, RestoreOptions};
use kopiur_api::{
    ManualRunMode, ObjectRef, RestoreSource, RestoreTarget, Snapshot, SnapshotPolicy,
};
use kopiur_ops::actions::catalog;
use kopiur_ops::actions::restore::{RestoreRequest, build_restore, create_restore};
use kopiur_ops::actions::snapshot::{SnapshotNowRequest, create_snapshots, plan_snapshots};
use kopiur_ops::maintenance::{self, MaintenanceTarget};
use kopiur_ops::replication::{self, ReplicationKind};
use kopiur_ops::suspend::{self, SuspendReport, SuspendableKind};
use kopiur_ops::{OpsCtx, OpsError, Scope, classify_kube, scope_suffix};

use kopiur_ui_model::requests::{
    MaintenanceRunBody, ReplicationRunBody, RepositoryRefBody, RestoreBody, RestoreSourceBody,
    RestoreTargetBody, ScanCatalogBody, SnapshotNowBody, SuspendBody,
};
use kopiur_ui_model::views::{ActionReceipt, SnapshotRefView};

use crate::AppState;
use crate::api::RepositoryKindPath;
use crate::api::problem::{ApiError, problem, request_path};
use crate::auth::identity::Identity;
use crate::auth::{CurrentIdentity, mutation_guard};
use crate::config::FIELD_MANAGER;

/// Every mutating route, gated by [`mutation_guard`].
///
/// Mounted by [`crate::app`] under `/api/v1`, inside the identity middleware —
/// the guard here is the CSRF half, the middleware outside is the impersonation
/// half, and a route that escaped either would be a wiring bug rather than a
/// degraded mode (`CurrentIdentity` answers 500 rather than guessing a caller).
///
/// The layer is applied after every route is registered, so it covers all of
/// them; a route appended *below* the `.layer(..)` call would silently skip the
/// CSRF check, which is why nothing may follow it.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/actions/snapshot-now", post(snapshot_now))
        .route("/actions/restore", post(restore))
        .route("/actions/suspend", post(set_suspended))
        .route("/actions/maintenance-run", post(maintenance_run))
        .route("/actions/replication-run", post(replication_run))
        .route("/actions/scan-catalog", post(scan_catalog))
        .route("/snapshots/{namespace}/{name}", delete(delete_snapshot))
        .layer(axum::middleware::from_fn(mutation_guard))
}

// --- body extraction --------------------------------------------------------

/// [`axum::Json`], but a malformed body is an `application/problem+json` 400
/// instead of axum's plain-text rejection.
///
/// The point is the message: every request type is
/// `#[serde(deny_unknown_fields)]`, so a mistyped field name is a *rejection*
/// rather than a silently ignored option — and that is only useful if the caller
/// is told which field. serde's own message names it, so it is carried into
/// `what` verbatim rather than paraphrased.
///
/// Two rejections, not one. A body that exceeded axum's length limit is a 413
/// `body-too-large`, because "your request is malformed" is a false diagnosis
/// that sends the caller looking for a typo they do not have. Everything else is
/// the 400 above.
///
/// The remaining variants axum would status differently — `MissingJsonContentType`
/// is a 415 there — collapse into the 400 without losing anything, because
/// [`crate::auth::csrf`] already refuses a mutating request whose body is not
/// `application/json`, so they are unreachable behind the guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApiJson<T>(pub T);

impl<T, S> FromRequest<S> for ApiJson<T>
where
    axum::Json<T>: FromRequest<S, Rejection = JsonRejection>,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        // `request_path`, not `req.uri()`: every mutating route is nested under
        // `/api/v1`, where the prefix has been stripped by the time this runs.
        let path = request_path(req.extensions(), req.uri());
        match axum::Json::<T>::from_request(req, state).await {
            Ok(axum::Json(value)) => Ok(Self(value)),
            Err(rejection) => Err(rejected_body(&rejection).with_instance(path)),
        }
    }
}

/// Which problem one [`JsonRejection`] becomes.
///
/// `JsonRejection` is `#[non_exhaustive]`, so this cannot be an exhaustive match
/// — the `_` arm is the compiler's requirement, not a shortcut. Everything the
/// wildcard catches is a body kopiur-ui could not read, which is what
/// `invalid-body` says.
fn rejected_body(rejection: &JsonRejection) -> ApiError {
    match rejection {
        // axum's own body-length limit tripped. The body was never parsed, so
        // serde has nothing to say about it and `body_text()` is about the
        // length rather than the content.
        JsonRejection::BytesRejection(_) => body_too_large(rejection.body_text()),
        _ => invalid_body(rejection.body_text()),
    }
}

/// The 400 every rejected body — malformed JSON, an unknown field, a wrong type,
/// or a field combination the CRD cannot express — is answered with.
fn invalid_body(detail: impl Into<String>) -> ApiError {
    problem(
        400,
        "invalid-body",
        format!("kopiur-ui could not read the request: {}", detail.into()),
        "Nothing was created or changed.",
        "correct the request and try again, or reload the page",
    )
}

/// The 413 for a body that exceeded the server's length limit.
///
/// Distinct from [`invalid_body`] because the remediation is the opposite one:
/// nothing about the request's *shape* is wrong, so telling the caller to fix
/// their JSON would send them hunting for a defect that is not there.
fn body_too_large(detail: impl Into<String>) -> ApiError {
    problem(
        413,
        "body-too-large",
        format!(
            "kopiur-ui refused the request because its body is too large: {}",
            detail.into()
        ),
        "Nothing was created or changed.",
        "send only the fields the action needs, or split a long list across requests",
    )
}

// --- shared plumbing --------------------------------------------------------

/// The per-request `kopiur_ops` context: the caller's impersonating client, the
/// namespace the action names, and the UI's field manager.
///
/// Built fresh per request rather than held in state — the client is the
/// caller's, so it can never be reused for a different identity, and the scope is
/// whatever this one body asked for.
fn ops_ctx(app: &AppState, id: &Identity, namespace: &str) -> Result<OpsCtx, ApiError> {
    let client = app.auth.clients.client_for(id).map_err(|e| {
        problem(
            500,
            "impersonation-failed",
            "kopiur-ui could not build a Kubernetes client for your identity.",
            format!("Constructing the impersonating client failed: {e}"),
            "retry; if it persists, check the kopiur-ui logs and its ServiceAccount token mount",
        )
    })?;
    Ok(OpsCtx {
        client,
        namespace: namespace.to_string(),
        scope: Scope::Namespace(namespace.to_string()),
        field_manager: FIELD_MANAGER.to_string(),
    })
}

/// The `OpsError` a missing object produces, so a 404 raised here renders exactly
/// like a 404 the apiserver produced.
fn not_found(kind: &'static str, plural: &'static str, namespace: &str, name: &str) -> OpsError {
    OpsError::NotFound {
        kind,
        plural,
        name: name.to_string(),
        scope: scope_suffix(Some(namespace)),
        scope_flag: format!(" -n {namespace}"),
    }
}

/// A just-created object as the wire reference the SPA links to.
///
/// Generic over the kind because `Snapshot` and `Restore` need the identical
/// treatment and a second hand-written copy is how the two would drift.
///
/// The two absent-metadata cases are deliberately not symmetric. A missing
/// namespace is *recoverable*: the action ran in exactly one namespace, so
/// `fallback_namespace` is not a guess, it is the answer. A missing name is not
/// — there is nothing to substitute, and `{"name": ""}` would hand the SPA a
/// link that resolves to nothing. The apiserver always echoes a name on a
/// created object, so this is unreachable in practice; making it an `internal`
/// problem keeps the one impossible state from degrading into a wrong answer.
fn created_ref<K: kube::Resource<DynamicType = ()>>(
    object: &K,
    fallback_namespace: &str,
) -> Result<SnapshotRefView, ApiError> {
    let meta = object.meta();
    let name = meta.name.clone().ok_or_else(|| {
        problem(
            500,
            "internal",
            format!(
                "kopiur-ui created a {} but the API server returned it without a name.",
                K::kind(&())
            ),
            "This is unexpected; kopiur-ui cannot link to the new object.",
            "the object was probably created, so check the namespace before retrying, and \
             report this at https://github.com/home-operations/kopiur/issues",
        )
    })?;

    Ok(SnapshotRefView {
        namespace: meta
            .namespace
            .clone()
            .unwrap_or_else(|| fallback_namespace.to_string()),
        name,
    })
}

/// A receipt for an action that stamped a request rather than creating anything.
fn requested(kind: impl Into<String>, requested_at: String, note: Option<String>) -> ActionReceipt {
    ActionReceipt {
        kind: kind.into(),
        created: Vec::new(),
        requested_at: Some(requested_at),
        note,
    }
}

// --- string -> closed enum --------------------------------------------------

/// Accepted spellings for one suspendable kind: the kebab-case token the SPA
/// sends, and the lowercased CRD kind a hand-written request is likely to use.
const SUSPENDABLE_KINDS: &[(&str, &str, SuspendableKind)] = &[
    ("policy", "snapshotpolicy", SuspendableKind::Policy),
    ("schedule", "snapshotschedule", SuspendableKind::Schedule),
    ("repository", "repository", SuspendableKind::Repository),
    (
        "cluster-repository",
        "clusterrepository",
        SuspendableKind::ClusterRepository,
    ),
    (
        "replication",
        "repositoryreplication",
        SuspendableKind::Replication,
    ),
    (
        "snapshot-replication",
        "snapshotreplication",
        SuspendableKind::SnapshotReplication,
    ),
];

/// Parse `SuspendBody::kind`.
///
/// Case-insensitive over both spellings in [`SUSPENDABLE_KINDS`], because the
/// field's own contract calls it "the CRD kind" while the SPA sends the
/// kebab-case token; accepting one and rejecting the other would fail a correct
/// request over a cosmetic difference. Anything else is a 400 listing every
/// accepted token — never a default, because suspending the wrong kind of object
/// stops backups the caller did not ask to stop.
fn suspendable_kind(raw: &str) -> Result<SuspendableKind, ApiError> {
    let want = raw.trim().to_ascii_lowercase();
    SUSPENDABLE_KINDS
        .iter()
        .find(|(token, crd, _)| *token == want || *crd == want)
        .map(|(_, _, kind)| *kind)
        .ok_or_else(|| {
            invalid_body(format!(
                "{raw:?} is not a suspendable kind; expected one of {}",
                SUSPENDABLE_KINDS
                    .iter()
                    .map(|(token, _, _)| *token)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })
}

/// Parse a repository kind — `ScanCatalogBody::kind` and
/// `RepositoryRefBody::kind`.
///
/// [`RepositoryKindPath::parse`], the same parser the two `{kind}` path routes
/// read their segment with. It used to hand-match the three spellings here, and
/// they happened to agree — which is exactly how the drift between the read
/// route and the browse route began, and its refusal already listed only two of
/// the three it accepted. One table, one parser, one error text.
fn repository_kind(raw: &str) -> Result<RepositoryKind, ApiError> {
    RepositoryKindPath::parse(raw)
        .map(RepositoryKindPath::kind)
        .ok_or_else(|| {
            invalid_body(format!(
                "{raw:?} is not a repository kind; expected one of {}",
                RepositoryKindPath::accepted_spellings()
            ))
        })
}

/// Parse `MaintenanceRunBody::mode` with the operator's own annotation parser, so
/// the UI cannot accept a mode the reconciler would not honor.
fn manual_run_mode(raw: &str) -> Result<ManualRunMode, ApiError> {
    ManualRunMode::parse(raw.trim()).ok_or_else(|| {
        invalid_body(format!(
            "{raw:?} is not a maintenance run mode; expected quick or full"
        ))
    })
}

/// The namespace a namespaced action runs in, refusing an empty one.
///
/// Every namespace input in this module goes through here, including the four
/// that are a required `String` on the wire. Required is not the same as
/// non-empty: a Helm chart renders a nulled value as `""`, and a hand-written
/// request can send it outright. `Api::namespaced(client, "")` does not fail —
/// it builds `.../namespaces//<plural>`, a URL naming a *different* collection —
/// so an empty namespace has to be a 400 rather than a request against whatever
/// that resolves to.
fn require_namespace<'a>(kind_label: &str, namespace: &'a str) -> Result<&'a str, ApiError> {
    if namespace.is_empty() {
        return Err(invalid_body(format!(
            "namespace is required for {kind_label}, which is a namespaced kind"
        )));
    }
    Ok(namespace)
}

/// [`require_namespace`] for the two bodies whose namespace is optional because
/// the kind may be cluster-scoped.
///
/// A cluster-scoped kind needs none, and one sent anyway is meaningless rather
/// than malformed — the CRD has no namespace for it to disagree with — so it is
/// dropped instead of refused.
fn action_namespace(
    namespaced: bool,
    kind_label: &str,
    namespace: Option<&str>,
) -> Result<Option<String>, ApiError> {
    if !namespaced {
        return Ok(None);
    }
    require_namespace(kind_label, namespace.unwrap_or_default()).map(|ns| Some(ns.to_string()))
}

/// Which [`MaintenanceTarget`] a run request names.
///
/// Exactly one of `name` and `repository`: naming both is ambiguous (they can
/// disagree, and firing at a guess would run maintenance on the wrong
/// repository), naming neither says nothing at all. Both are 400s rather than a
/// precedence rule, so the caller learns which field to drop.
fn maintenance_target(body: &MaintenanceRunBody) -> Result<MaintenanceTarget, ApiError> {
    match (body.name.as_deref(), body.repository.as_ref()) {
        (Some(name), None) => Ok(MaintenanceTarget::Named(name.to_string())),
        (None, Some(repo)) => Ok(MaintenanceTarget::ByRepository {
            kind: repository_kind(&repo.kind)?,
            name: repo.name.clone(),
        }),
        (Some(_), Some(_)) => Err(invalid_body(
            "name and repository both name a maintenance target; send exactly one",
        )),
        (None, None) => Err(invalid_body(
            "neither name nor repository was given; send exactly one to say which Maintenance \
             to run",
        )),
    }
}

/// Map a wire repository reference onto the CRD's own.
fn repository_ref(body: &RepositoryRefBody) -> Result<RepositoryRef, ApiError> {
    let kind = repository_kind(&body.kind)?;
    Ok(RepositoryRef {
        kind,
        name: body.name.clone(),
        // Meaningless for a ClusterRepository (and forbidden on the CRD), so it
        // is dropped here rather than sent for the apiserver to reject.
        namespace: match kind {
            RepositoryKind::Repository => body.namespace.clone(),
            RepositoryKind::ClusterRepository => None,
        },
    })
}

// --- restore mapping --------------------------------------------------------

/// Map [`RestoreSourceBody`] onto the CRD's `RestoreSource`.
///
/// `source_path` is `RestoreBody::source_path`: a **source selector**, not a
/// subtree filter. It says which of a repository's kopia source paths to READ
/// from — the case that needs it is a multi-PVC `pvcSelector` policy, where each
/// member wrote its own `/pvc/<name>` source and the restore has to name the one
/// it wants. It does not change what gets written, and it cannot restore part of
/// a snapshot; `FromPolicy::source_path` says so in the CRD itself.
///
/// It is a property of the *source*, so where it lands depends on which source
/// this is — and one of the three has no selector at all:
///
/// * `fromPolicy` — fills [`FromPolicy::source_path`], overriding the path
///   kopiur would otherwise derive from the policy's `sourcePathStrategy`.
/// * `identity` — the variant carries its own `sourcePath` (it is a component of
///   the kopia identity being addressed); the body-level one fills it in only
///   when the variant left it unset, so the more specific value always wins.
/// * `snapshotRef` — refused. A `Snapshot` *is* one already-selected source, so
///   there is no selector to set; the CRD gives `RestoreSource::SnapshotRef` only
///   a name and a namespace. Accepting the field and dropping it would let a
///   caller believe they had picked a source when the snapshot they named had
///   already picked it for them — the CLI refuses the same combination
///   (`--source-path` is `fromPolicy`-only).
fn restore_source(
    body: &RestoreSourceBody,
    source_path: Option<&str>,
) -> Result<RestoreSource, ApiError> {
    match body {
        RestoreSourceBody::SnapshotRef { name, namespace } => {
            if source_path.is_some() {
                return Err(invalid_body(
                    "sourcePath cannot be used with a snapshotRef source. Drop sourcePath, or \
                     use a fromPolicy or identity source",
                ));
            }
            Ok(RestoreSource::SnapshotRef(ObjectRef {
                name: name.clone(),
                namespace: namespace.clone(),
            }))
        }
        RestoreSourceBody::FromPolicy {
            name,
            namespace,
            as_of,
            offset,
        } => Ok(RestoreSource::FromPolicy(FromPolicy {
            name: name.clone(),
            namespace: namespace.clone(),
            as_of: as_of.clone(),
            // The CRD's own default: 0 is the latest snapshot.
            offset: i64::from(offset.unwrap_or(0)),
            source_path: source_path.map(str::to_string),
        })),
        RestoreSourceBody::Identity {
            username,
            hostname,
            source_path: identity_path,
            snapshot_id,
        } => Ok(RestoreSource::Identity(IdentitySource {
            username: username.clone(),
            hostname: hostname.clone(),
            source_path: identity_path
                .clone()
                .or_else(|| source_path.map(str::to_string)),
            snapshot_id: snapshot_id.clone(),
            // Point-in-time selection over a raw identity is not on the UI's form
            // yet; `None` leaves the operator picking the newest match, which is
            // what an omitted field has always meant.
            as_of: None,
            offset: None,
        })),
    }
}

/// Map [`RestoreTargetBody`] onto the CRD's `RestoreTarget`.
///
/// The wire type has no populator variant on purpose: a populator restore is
/// claimed by a PVC's `dataSourceRef`, so it is authored alongside that PVC in
/// Git rather than fired from a button.
fn restore_target(body: &RestoreTargetBody) -> RestoreTarget {
    match body {
        RestoreTargetBody::PvcRef { name } => RestoreTarget::PvcRef(ObjectRef {
            name: name.clone(),
            // Always the Restore's own namespace: a restore writes into a claim
            // its mover Job can mount, and that Job runs where the Restore is.
            namespace: None,
        }),
        RestoreTargetBody::Pvc {
            name,
            storage_class_name,
            size,
        } => RestoreTarget::Pvc(PvcTemplate {
            name: name.clone(),
            storage_class_name: storage_class_name.clone(),
            capacity: Some(size.clone()),
            // Empty means "the CRD's default", which is `[ReadWriteOnce]`.
            access_modes: Vec::new(),
        }),
    }
}

/// `spec.options` for the one knob the UI exposes, or `None` when it was not set.
///
/// `RestoreBody::overwrite` is documented as "overwrite files that already exist
/// on the target", so it maps to `overwriteFiles` and nothing else — the
/// directory and symlink knobs keep kopia's defaults rather than being swept
/// along by a checkbox that never mentioned them.
fn restore_options(overwrite: Option<bool>) -> Option<RestoreOptions> {
    overwrite.map(|overwrite_files| RestoreOptions {
        overwrite_files: Some(overwrite_files),
        ..RestoreOptions::default()
    })
}

/// `spec.selection` for a partial restore (#689), or `None` when no path was
/// given — an empty list is "restore everything", never an empty selection the
/// CRD would reject. Blank entries (a trailing newline in the form) are
/// dropped; everything else is passed verbatim for the shared validator to
/// judge, so the console and the webhook can never disagree on a path.
fn restore_selection(paths: Option<&[String]>) -> Option<PathSelection> {
    let paths: Vec<String> = paths
        .unwrap_or_default()
        .iter()
        .filter(|p| !p.trim().is_empty())
        .cloned()
        .collect();
    (!paths.is_empty()).then_some(PathSelection { paths })
}

/// The full `kopiur_ops` request for one [`RestoreBody`].
fn restore_request(body: &RestoreBody) -> Result<RestoreRequest, ApiError> {
    Ok(RestoreRequest {
        source: restore_source(&body.source, body.source_path.as_deref())?,
        target: restore_target(&body.target),
        repository: body.repository.as_ref().map(repository_ref).transpose()?,
        options: restore_options(body.overwrite),
        selection: restore_selection(body.paths.as_deref()),
        // Missing-snapshot behavior, credential projection and the mover's
        // failure controls are deployment policy, not per-click choices: `None`
        // leaves the operator's defaults, exactly as a bare `kubectl kopiur
        // restore` does.
        policy: None,
        credential_projection: false,
        failure_policy: None,
        name: body.name.clone(),
    })
}

// --- handlers ---------------------------------------------------------------

/// `POST /actions/snapshot-now` — run a `SnapshotPolicy` right now.
///
/// The policy is read LIVE through the caller's impersonated client — never the
/// reflector cache, see the module header — and handed to the shared planner,
/// which mints the same fan-out cells a `SnapshotSchedule` slot would. `201` with
/// every `Snapshot` created; plural, because a `pvcSelector` or multi-repository
/// policy fans out.
async fn snapshot_now(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    ApiJson(body): ApiJson<SnapshotNowBody>,
) -> Result<(StatusCode, axum::Json<ActionReceipt>), ApiError> {
    let namespace = require_namespace("SnapshotPolicy", &body.namespace)?;
    let ctx = ops_ctx(&app, &id, namespace)?;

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
async fn restore(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    ApiJson(body): ApiJson<RestoreBody>,
) -> Result<(StatusCode, axum::Json<ActionReceipt>), ApiError> {
    let namespace = require_namespace("Restore", &body.namespace)?;
    let ctx = ops_ctx(&app, &id, namespace)?;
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
async fn delete_snapshot(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    Path((namespace, name)): Path<(String, String)>,
) -> Result<(StatusCode, axum::Json<ActionReceipt>), ApiError> {
    // The path parameter gets the same guard as every body namespace: a route
    // match is not a promise that the segment is non-empty.
    let namespace = require_namespace("Snapshot", &namespace)?;
    let ctx = ops_ctx(&app, &id, namespace)?;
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

/// The note explaining that a just-deleted `Snapshot` is being held back.
///
/// One re-read, best effort. The delete already succeeded, so a failure here
/// costs the caller an explanation, not the action — reporting a 500 for it would
/// claim the deletion failed when it did not. It is logged rather than swallowed.
async fn deletion_hold_note(api: &Api<Snapshot>, name: &str) -> Option<String> {
    let snapshot = match api.get_opt(name).await {
        Ok(found) => found?,
        Err(e) => {
            tracing::warn!(
                error = %e,
                snapshot = name,
                "deletion accepted, but re-reading the Snapshot failed; cannot report a \
                 mass-deletion hold"
            );
            return None;
        }
    };
    hold_note(&snapshot)
}

/// **Pure.** The note for a `Snapshot` the mass-deletion breaker is holding.
///
/// Split from the re-read so the *decision* is fixture-testable: this string is
/// what the SPA renders as the answer to "the snapshot is still there, why?",
/// and a receipt that lost it would leave a `202` looking like a completed
/// deletion. The condition is [`DELETION_HELD_CONDITION`] at `True` — the same
/// condition the controller writes and `kubectl kopiur` reads, not a second
/// opinion about what "held" means.
fn hold_note(snapshot: &Snapshot) -> Option<String> {
    let held = snapshot
        .status
        .as_ref()
        .map(|s| s.conditions.as_slice())
        .unwrap_or_default()
        .iter()
        .any(|c| c.type_ == DELETION_HELD_CONDITION && c.status == "True");

    held.then(|| {
        "deletion is held by the repository's mass-deletion breaker; a cluster admin can \
         release it with the allow-mass-deletion annotation"
            .to_string()
    })
}

/// `POST /actions/suspend` — flip one object's `spec.suspend`.
///
/// `200`, not `202`: the flip is the whole action and it is complete when the
/// patch returns. The value is explicit rather than a toggle, so two people
/// clicking at once converge instead of undoing each other, and asking for the
/// value already in place writes nothing at all.
async fn set_suspended(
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
    let ctx = ops_ctx(&app, &id, namespace.as_deref().unwrap_or_default())?;
    let report =
        suspend::set_suspended(&ctx, kind, namespace.as_deref(), &body.name, body.suspend).await?;

    Ok(axum::Json(ActionReceipt {
        kind: report.kind.to_string(),
        created: Vec::new(),
        requested_at: None,
        note: Some(suspend_note(&report)),
    }))
}

/// What the flip actually did, including "nothing" — an idempotent no-op is a
/// success the caller should be able to tell apart from a change.
fn suspend_note(report: &SuspendReport) -> String {
    let scope = report
        .namespace
        .as_deref()
        .map(|ns| format!(" in namespace {ns}"))
        .unwrap_or_default();
    let verb = if report.desired {
        "suspended"
    } else {
        "resumed"
    };
    if report.previous == report.desired {
        format!(
            "{}/{}{scope} was already {verb}; nothing was changed",
            report.kind, report.name
        )
    } else {
        format!("{}/{}{scope} is now {verb}", report.kind, report.name)
    }
}

/// `POST /actions/maintenance-run` — ask for a maintenance run now.
///
/// `202`: this stamps the run-request annotation the `Maintenance` reconciler
/// honors, and the returned `requestedAt` is the token `status.manualRun` echoes
/// back — the SPA matches on it so a previous run's outcome cannot be mistaken
/// for this one's.
async fn maintenance_run(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    ApiJson(body): ApiJson<MaintenanceRunBody>,
) -> Result<(StatusCode, axum::Json<ActionReceipt>), ApiError> {
    let target = maintenance_target(&body)?;
    let mode = manual_run_mode(&body.mode)?;
    let namespace = require_namespace("Maintenance", &body.namespace)?;
    let ctx = ops_ctx(&app, &id, namespace)?;

    let maint = maintenance::resolve(&ctx, &target).await?;
    let requested_at = maintenance::request_run(&ctx, &maint, mode, Utc::now()).await?;

    Ok((
        StatusCode::ACCEPTED,
        axum::Json(requested("Maintenance", requested_at, None)),
    ))
}

/// `POST /actions/replication-run` — ask for a replication run now.
///
/// `kind` is optional and detection is the default, because a caller who knows a
/// name usually does not care which of the two CRDs holds it. Detection reads
/// both kinds and refuses when one name exists in both rather than guessing which
/// replication to fire — and `kind` is how the caller answers that refusal, which
/// is why the remediation on `OpsError::AmbiguousTarget` names this field.
async fn replication_run(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    ApiJson(body): ApiJson<ReplicationRunBody>,
) -> Result<(StatusCode, axum::Json<ActionReceipt>), ApiError> {
    let stated = body.kind.as_deref().map(replication_kind).transpose()?;
    let namespace = require_namespace("replication resources", &body.namespace)?;
    let ctx = ops_ctx(&app, &id, namespace)?;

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

/// Accepted spellings for one replication kind: the kebab-case token and the
/// lowercased CRD kind, exactly as [`SUSPENDABLE_KINDS`] does it.
const REPLICATION_KINDS: &[(&str, &str, ReplicationKind)] = &[
    (
        "replication",
        "repositoryreplication",
        ReplicationKind::RepositoryReplication,
    ),
    (
        "snapshot-replication",
        "snapshotreplication",
        ReplicationKind::SnapshotReplication,
    ),
];

/// Parse `ReplicationRunBody::kind`.
///
/// Same two-spelling, case-insensitive rule as [`suspendable_kind`] — a caller
/// who writes `RepositoryReplication` for one endpoint and `replication` for the
/// other should not have to remember which endpoint wanted which. Unknown input
/// is a 400 listing the accepted tokens rather than a silent fall back to
/// detection, because detection can pick the kind the caller was trying to rule
/// out.
fn replication_kind(raw: &str) -> Result<ReplicationKind, ApiError> {
    let want = raw.trim().to_ascii_lowercase();
    REPLICATION_KINDS
        .iter()
        .find(|(token, crd, _)| *token == want || *crd == want)
        .map(|(_, _, kind)| *kind)
        .ok_or_else(|| {
            invalid_body(format!(
                "{raw:?} is not a replication kind; expected one of {}, or omit kind to \
                 detect it from the name",
                REPLICATION_KINDS
                    .iter()
                    .flat_map(|(token, _, kind)| [*token, replication_kind_label(*kind)])
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })
}

/// The CRD kind name for a replication kind. Exhaustive over [`ReplicationKind`],
/// so a third replication kind cannot compile until the receipt names it.
fn replication_kind_label(kind: ReplicationKind) -> &'static str {
    match kind {
        ReplicationKind::RepositoryReplication => "RepositoryReplication",
        ReplicationKind::SnapshotReplication => "SnapshotReplication",
    }
}

/// `POST /actions/scan-catalog` — re-materialize a repository's discovered
/// snapshots now.
///
/// `202` with the scan token that was stamped. The token is second-precision, so
/// a burst of clicks collapses onto one honored scan rather than starting a
/// bootstrap Job per click.
async fn scan_catalog(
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
    let ctx = ops_ctx(&app, &id, namespace.as_deref().unwrap_or_default())?;
    let token =
        catalog::request_scan(&ctx, kind, namespace.as_deref(), &body.name, Utc::now()).await?;

    Ok((
        StatusCode::ACCEPTED,
        axum::Json(requested(kind.kind_str(), token, None)),
    ))
}

#[cfg(test)]
mod tests;
