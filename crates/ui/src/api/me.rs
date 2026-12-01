//! `GET /api/v1/me` — who the backend thinks the caller is, and the coarse
//! capabilities the SPA uses to enable or hide controls.
//!
//! # Capabilities are an affordance, never an authorization
//!
//! Every flag here is the answer to a `SubjectAccessReview`-shaped question
//! asked on the caller's behalf. It decides whether a button is greyed out, and
//! nothing else: the real request is still impersonated and still re-authorized
//! by the apiserver, so a stale or wrong `true` here costs a nicer error message,
//! not a permission. That is why an unanswerable probe degrades to `false` only
//! when the *authorizer* said no — an error asking the question is surfaced,
//! never read as an allow.
//!
//! # Two paths, one question
//!
//! In cache mode the UI already holds a `SubjectAccessReview` cache keyed by
//! identity, so the Kopiur verbs are answered from it. In impersonated mode
//! there is no cache, so the caller's own client posts a
//! `SelfSubjectAccessReview` — which the apiserver answers about the
//! impersonated user, i.e. about the caller. `pods/exec` takes the
//! `SelfSubjectAccessReview` path in *both* modes: it is a core-group
//! subresource, and the UI's `SarCache` deliberately only asks about the kopiur
//! API group.

use axum::extract::State;
use axum::{Json, Router, routing::get};
use k8s_openapi::api::authorization::v1::{
    ResourceAttributes, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec,
};
use kube::api::{Api, PostParams};

use kopiur_ops::{OpsError, classify_kube};
use kopiur_ui_model::identity::{Capabilities, Me};

use crate::AppState;
use crate::api::problem::ApiError;
use crate::api::{NamespaceQuery, UiQuery, client_for};
use crate::auth::CurrentIdentity;
use crate::auth::identity::Identity;
use crate::cache::Source;
use crate::cache::authz::KOPIUR_GROUP;

/// This module's routes, relative to `/api/v1`.
pub fn router() -> Router<AppState> {
    Router::new().route("/me", get(handler))
}

/// Whether a probe is asked about the namespace `/me` was called for.
///
/// A closed enum rather than a `bool` so the cluster-scoped case has to be
/// stated: asking a namespaced review about `clusterrepositories` would report a
/// `RoleBinding` grant that cannot authorize the write, which is a `true` the
/// apiserver then contradicts at click time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeScope {
    /// Asked in the namespace the caller named; cluster-wide when they named
    /// none.
    Namespaced,
    /// Always asked cluster-wide, because the resource is cluster-scoped.
    ClusterScoped,
}

/// One capability probe: a verb on a resource, in an API group.
struct Probe {
    verb: &'static str,
    group: &'static str,
    resource: &'static str,
    subresource: Option<&'static str>,
    scope: ProbeScope,
}

impl Probe {
    /// The namespace this probe's review carries, given the one `/me` was asked
    /// about. Exhaustive over [`ProbeScope`].
    fn namespace<'a>(&self, asked: Option<&'a str>) -> Option<&'a str> {
        match self.scope {
            ProbeScope::Namespaced => asked,
            ProbeScope::ClusterScoped => None,
        }
    }
}

/// Every Kopiur write the API performs, as the review that authorizes it.
///
/// One probe per (verb, resource) rather than one per button: `scan-catalog` and
/// `suspend kind: repository` both patch `repositories`, and asking twice would
/// be two round trips for one answer. `Capabilities`' own docs carry the
/// button-to-flag table.
const CREATE_SNAPSHOTS: Probe = Probe {
    verb: "create",
    group: KOPIUR_GROUP,
    resource: "snapshots",
    subresource: None,
    scope: ProbeScope::Namespaced,
};
const DELETE_SNAPSHOTS: Probe = Probe {
    verb: "delete",
    group: KOPIUR_GROUP,
    resource: "snapshots",
    subresource: None,
    scope: ProbeScope::Namespaced,
};
const CREATE_RESTORES: Probe = Probe {
    verb: "create",
    group: KOPIUR_GROUP,
    resource: "restores",
    subresource: None,
    scope: ProbeScope::Namespaced,
};
const PATCH_POLICIES: Probe = Probe {
    verb: "patch",
    group: KOPIUR_GROUP,
    resource: "snapshotpolicies",
    subresource: None,
    scope: ProbeScope::Namespaced,
};
const PATCH_SCHEDULES: Probe = Probe {
    verb: "patch",
    group: KOPIUR_GROUP,
    resource: "snapshotschedules",
    subresource: None,
    scope: ProbeScope::Namespaced,
};
const PATCH_REPOSITORIES: Probe = Probe {
    verb: "patch",
    group: KOPIUR_GROUP,
    resource: "repositories",
    subresource: None,
    scope: ProbeScope::Namespaced,
};
/// `ClusterRepository` is cluster-scoped, so its review must be too.
const PATCH_CLUSTER_REPOSITORIES: Probe = Probe {
    verb: "patch",
    group: KOPIUR_GROUP,
    resource: "clusterrepositories",
    subresource: None,
    scope: ProbeScope::ClusterScoped,
};
const PATCH_MAINTENANCES: Probe = Probe {
    verb: "patch",
    group: KOPIUR_GROUP,
    resource: "maintenances",
    subresource: None,
    scope: ProbeScope::Namespaced,
};
const PATCH_REPOSITORY_REPLICATIONS: Probe = Probe {
    verb: "patch",
    group: KOPIUR_GROUP,
    resource: "repositoryreplications",
    subresource: None,
    scope: ProbeScope::Namespaced,
};
const PATCH_SNAPSHOT_REPLICATIONS: Probe = Probe {
    verb: "patch",
    group: KOPIUR_GROUP,
    resource: "snapshotreplications",
    subresource: None,
    scope: ProbeScope::Namespaced,
};
/// A browse session IS a `batch/v1` Job — `kopiur_ops::browse::session` creates
/// one and `delete_session` removes it — so starting and stopping one are
/// reviewed on `jobs`, not on the exec that reads through it.
const CREATE_SESSION_JOBS: Probe = Probe {
    verb: "create",
    group: "batch",
    resource: "jobs",
    subresource: None,
    scope: ProbeScope::Namespaced,
};
const DELETE_SESSION_JOBS: Probe = Probe {
    verb: "delete",
    group: "batch",
    resource: "jobs",
    subresource: None,
    scope: ProbeScope::Namespaced,
};
/// Reading through a session execs into its mover pod.
const EXEC_SESSIONS: Probe = Probe {
    verb: "create",
    group: "",
    resource: "pods",
    subresource: Some("exec"),
    scope: ProbeScope::Namespaced,
};

/// **Pure.** Assemble the answer, given the identity and the probe results.
///
/// Split out so the projection is testable without an apiserver: everything
/// interesting about `/me` except the capability booleans is a rename of
/// [`Identity`]'s fields.
pub fn view_me(id: &Identity, namespace: Option<&str>, can: Capabilities) -> Me {
    Me {
        user: id.user.clone(),
        groups: id.groups.clone(),
        dropped_groups: id.dropped_groups.clone(),
        email: id.email.clone(),
        source: id.source.clone(),
        namespace: namespace.map(str::to_string),
        can,
    }
}

/// Ask the apiserver, as the caller, whether they may do this.
///
/// A `SelfSubjectAccessReview` posted with an impersonating client is answered
/// about the impersonated user, so this is the caller's own answer rather than
/// the UI ServiceAccount's.
async fn self_review(
    client: &kube::Client,
    probe: &Probe,
    namespace: Option<&str>,
) -> Result<bool, OpsError> {
    let review = SelfSubjectAccessReview {
        metadata: Default::default(),
        spec: SelfSubjectAccessReviewSpec {
            resource_attributes: Some(ResourceAttributes {
                verb: Some(probe.verb.to_string()),
                group: Some(probe.group.to_string()),
                resource: Some(probe.resource.to_string()),
                subresource: probe.subresource.map(str::to_string),
                namespace: probe.namespace(namespace).map(str::to_string),
                ..Default::default()
            }),
            ..Default::default()
        },
        status: None,
    };
    let api: Api<SelfSubjectAccessReview> = Api::all(client.clone());
    let reviewed = api
        .create(&PostParams::default(), &review)
        .await
        .map_err(|e| {
            classify_kube(
                "create",
                "SelfSubjectAccessReview",
                "selfsubjectaccessreviews",
                None,
                None,
                e,
            )
        })?;
    Ok(reviewed.status.is_some_and(|s| s.allowed))
}

/// Answer one Kopiur probe by whichever route this deployment reads through.
///
/// Exhaustive over [`Source`], so a third read source cannot be added without
/// someone deciding how it answers an authorization question — the one place
/// where getting it wrong would mean showing a user controls they cannot use.
async fn kopiur_probe(
    app: &AppState,
    id: &Identity,
    client: &kube::Client,
    probe: &Probe,
    namespace: Option<&str>,
) -> Result<bool, OpsError> {
    match app.source.as_ref() {
        Source::Cache { sar, .. } => {
            sar.allowed(
                id,
                probe.verb,
                probe.resource,
                probe.namespace(namespace),
                None,
            )
            .await
        }
        Source::Impersonated => self_review(client, probe, namespace).await,
    }
}

/// `GET /api/v1/me?namespace=`
async fn handler(
    State(app): State<AppState>,
    CurrentIdentity(id): CurrentIdentity,
    UiQuery(q): UiQuery<NamespaceQuery>,
) -> Result<Json<Me>, ApiError> {
    let namespace = q.namespace.as_deref();
    let client = client_for(&app, &id)?;

    // Concurrently: thirteen reviews, and in impersonated mode each is its own
    // apiserver round trip. Run in series they would put twelve extra latencies
    // on a call the SPA makes again for every namespace it scopes to. Each
    // future is bound to the field it answers rather than collected
    // positionally, so a probe cannot end up wired to the wrong flag.
    //
    // The last three are always `SelfSubjectAccessReview`s: `SarCache` asks only
    // about the kopiur API group, so routing `jobs` (batch) or `pods/exec`
    // (core, and a subresource) through it would silently answer a different
    // question.
    let (
        create_snapshots,
        delete_snapshots,
        create_restores,
        patch_policies,
        patch_schedules,
        patch_repositories,
        patch_cluster_repositories,
        patch_maintenances,
        patch_repository_replications,
        patch_snapshot_replications,
        create_session_jobs,
        delete_session_jobs,
        exec_sessions,
    ) = tokio::try_join!(
        kopiur_probe(&app, &id, &client, &CREATE_SNAPSHOTS, namespace),
        kopiur_probe(&app, &id, &client, &DELETE_SNAPSHOTS, namespace),
        kopiur_probe(&app, &id, &client, &CREATE_RESTORES, namespace),
        kopiur_probe(&app, &id, &client, &PATCH_POLICIES, namespace),
        kopiur_probe(&app, &id, &client, &PATCH_SCHEDULES, namespace),
        kopiur_probe(&app, &id, &client, &PATCH_REPOSITORIES, namespace),
        kopiur_probe(&app, &id, &client, &PATCH_CLUSTER_REPOSITORIES, namespace),
        kopiur_probe(&app, &id, &client, &PATCH_MAINTENANCES, namespace),
        kopiur_probe(
            &app,
            &id,
            &client,
            &PATCH_REPOSITORY_REPLICATIONS,
            namespace
        ),
        kopiur_probe(&app, &id, &client, &PATCH_SNAPSHOT_REPLICATIONS, namespace),
        self_review(&client, &CREATE_SESSION_JOBS, namespace),
        self_review(&client, &DELETE_SESSION_JOBS, namespace),
        self_review(&client, &EXEC_SESSIONS, namespace),
    )?;

    let can = Capabilities {
        create_snapshots,
        delete_snapshots,
        create_restores,
        patch_policies,
        patch_schedules,
        patch_repositories,
        patch_cluster_repositories,
        patch_maintenances,
        patch_repository_replications,
        patch_snapshot_replications,
        create_session_jobs,
        delete_session_jobs,
        exec_sessions,
    };

    Ok(Json(view_me(&id, namespace, can)))
}

#[cfg(test)]
mod tests;
