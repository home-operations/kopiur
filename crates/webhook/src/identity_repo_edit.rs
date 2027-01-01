//! Repository-edit identity-change guard at admission.
//!
//! A `Repository`/`ClusterRepository`'s `identityDefaults` (`cluster`,
//! `hostnameExpr`, `usernameExpr`) is a CEL recipe every consumer `SnapshotPolicy`
//! that doesn't override identity resolves against — and, like the rest of
//! identity resolution, it is re-rendered from the LIVE repository on every
//! reconcile/backup, not evaluated once and pinned — what's pinned instead is
//! a directly-specified value (guarded per-policy by the fork guard) rather
//! than a repository-derived default. So editing `identityDefaults` on a
//! repository with consumers that already have snapshot
//! history silently re-identifies all of them on their very next backup, with
//! **no per-policy edit** to acknowledge it: new snapshots land under a new kopia
//! lineage while the old lineage's `Snapshot` CRs keep competing with it in the
//! same GFS retention timeline (Kopiur pools a policy's CRs regardless of
//! identity — nothing is independently retained). This closes that hole, mirroring
//! [`crate::identity_fork`]'s per-policy guard but fleet-wide.
//!
//! A repository behind a kopia server has a second such edit: `snapshotIdentity`,
//! or the `login` while `snapshotIdentity` is `Login`, renames the kopia source
//! every policy is recorded under. No policy is exempt from that one, not even a
//! fully pinned one, because the login replaces the whole `username@hostname`.
//! [`check_recorded_names_change`] guards it with the same acknowledgement.
//!
//! ## Pure core + thin IO (mirrors [`crate::identity_fork`] / [`crate::identity_collision`])
//!
//! - The decision is the pure, unit-tested
//!   [`api::validate::detect_repository_identity_change`].
//! - [`check_repository_identity_change`] is the thin IO caller: it lists every
//!   `SnapshotPolicy` cluster-wide (exactly like
//!   [`crate::identity_collision::check_identity_collision`]), keeps the ones
//!   that reference the repository being edited, already have a successful
//!   snapshot, and don't pin both `username` and `hostname` explicitly (a fully
//!   pinned policy never consults the defaults), then calls the pure decision.
//! - It only fires when `identityDefaults` actually changed, and **degrades to
//!   allow** when it cannot make a confident decision (no client, or the LIST
//!   fails — e.g. a 403 under a namespaced Role install, or a transient apiserver
//!   blip) — the same fail-open posture as the collision/fork guards. A repository
//!   apply must never wedge on a best-effort admission check.
//!
//! ## Residual gap (by design, documented)
//!
//! A delete + re-apply of the repository is a CREATE, which carries no
//! `oldObject` to diff against, so this guard cannot fire on it — exactly like
//! the per-policy fork guard's CREATE gap. Nothing currently closes that gap; it
//! is a known, accepted limitation of admission-time guards in general.

use std::collections::BTreeMap;

use kopiur_api as api;

use api::backend::Backend;
use api::common::{Identity, IdentityDefaults, RepositoryKind, RepositoryRef};
use api::error::ValidationError;
use api::snapshot_policy::SnapshotPolicy;
use kube::{Api, Client, ResourceExt};

use crate::error::AdmissionError;
// The ONE release valve shared with the per-policy fork guard: both guards
// must accept exactly the same acknowledgement.
use crate::identity_fork::acknowledged;

/// Whether a consumer `SnapshotPolicy` is affected by a change to its
/// repository's `identityDefaults`: it must reference the repository being
/// edited (`policy_repo_key == self_key`, both computed by
/// [`crate::identity_collision::repo_key`]), have produced at least one
/// successful snapshot (else there is no history to orphan), and NOT pin both
/// `username` and `hostname` explicitly in `spec.identity` (a fully pinned
/// policy never consults the defaults, so a defaults edit can't re-identify it).
fn is_affected(
    policy_repo_key: &str,
    self_key: &str,
    has_history: bool,
    identity: Option<&Identity>,
) -> bool {
    if policy_repo_key != self_key || !has_history {
        return false;
    }
    let fully_pinned = identity.is_some_and(|i| i.username.is_some() && i.hostname.is_some());
    !fully_pinned
}

/// Which policies with snapshot history an edit re-identifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// An `identityDefaults` edit: those that resolve through the defaults.
    DefaultsUsers,
    /// A change of the recorded name: all of them.
    Everyone,
}

/// The `namespace/name` of every consumer `SnapshotPolicy` referencing the
/// repository keyed by `self_key` that already has snapshot history and that an
/// edit of this `reach` re-identifies (see [`is_affected`]). Fails open (empty vec, with a
/// `tracing::warn!`) when the list call fails — including a 403 under a
/// namespaced Role install, or a transient apiserver blip — a repository
/// apply must not wedge on a best-effort guard.
///
/// Lists `SnapshotPolicy` cluster-wide unconditionally — the same posture as
/// [`crate::identity_collision::check_identity_collision`]'s `Api::all`. A
/// namespaced `Repository` is not confined to same-namespace consumers:
/// `RepositoryRef.namespace` is a documented, supported cross-namespace
/// reference (see `api::common::RepositoryRef`, and
/// `controller::io::repo::resolve_repository_ref`, which honors it), so
/// scoping this LIST to the edited repository's own namespace would silently
/// miss a legitimate consumer in another namespace. `is_affected`'s
/// `repo_key` comparison — not the LIST scope — is what confines the match to
/// the repository actually being edited.
async fn affected_consumers(client: &Client, self_key: &str, reach: Reach) -> Vec<String> {
    let api: Api<SnapshotPolicy> = Api::all(client.clone());
    let policies = match api.list(&Default::default()).await {
        Ok(list) => list,
        Err(error) => {
            tracing::warn!(
                repo = self_key,
                %error,
                "could not list SnapshotPolicies for the identity change check; allowing"
            );
            return Vec::new();
        }
    };
    policies
        .into_iter()
        .filter_map(|p| {
            let ns = p.namespace()?;
            let has_history = p
                .status
                .as_ref()
                .is_some_and(|s| s.last_successful_snapshot.is_some());
            // Any-of over every ref the policy names (tolerant iterator): a
            // multi-repo policy is a consumer of the edited repository when
            // ANY of its refs matches (plan B5's repo-edit guard semantics;
            // single-repo behavior is unchanged).
            let pinned = match reach {
                Reach::DefaultsUsers => p.spec.identity.as_ref(),
                Reach::Everyone => None,
            };
            api::repository_refs(&p.spec)
                .any(|r| {
                    let key = crate::identity_collision::repo_key(r, &ns);
                    is_affected(&key, self_key, has_history, pinned)
                })
                .then(|| format!("{ns}/{}", p.name_any()))
        })
        .collect()
}

/// Outcome of the repository `identityDefaults`-edit guard: the deny error (if
/// any) plus the affected-consumer list, independent of whether the edit was
/// ultimately denied or allowed. [`api::validate::detect_repository_identity_change`]
/// already renders `consumers` into the deny message; the caller still needs the
/// same list when `error` is `None` and the change was acknowledged, to attach an
/// admission WARNING naming what was just re-identified.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdentityChangeOutcome {
    /// `Some` iff the edit is rejected.
    pub error: Option<ValidationError>,
    /// Affected consumers (`namespace/name`), whether or not the edit was
    /// ultimately allowed. Empty when `identityDefaults` didn't change, or the
    /// guard degraded to allow (no client / LIST failure).
    pub consumers: Vec<String>,
}

/// Check whether an UPDATE to a `Repository`/`ClusterRepository`'s
/// `identityDefaults` would re-identify a consumer `SnapshotPolicy` with
/// existing snapshot history. `self_key` is the edited repository's own
/// normalized key (build it with [`crate::identity_collision::repo_key`], e.g.
/// `"ClusterRepository/shared"` or `"Repository/billing/nas"`) so it compares
/// against each candidate policy's own resolved key the same way the collision
/// guard does. The consumer LIST (see [`affected_consumers`]) is always
/// cluster-wide, for both repository kinds.
///
/// Only does the LIST when `old_defaults != new_defaults` (a no-op edit never
/// needs to ask). Degrades to allow (empty consumers, no error, `tracing::warn!`)
/// when there is no client — a repository apply must not wedge on a webhook that
/// can't reach the API server for a best-effort check.
pub async fn check_repository_identity_change(
    client: Option<&Client>,
    self_key: &str,
    old_defaults: Option<&IdentityDefaults>,
    new_defaults: Option<&IdentityDefaults>,
    new_annotations: Option<&BTreeMap<String, String>>,
) -> IdentityChangeOutcome {
    if old_defaults == new_defaults {
        return IdentityChangeOutcome::default();
    }
    let Some(client) = client else {
        tracing::warn!(
            repo = self_key,
            "no Kubernetes client for the identityDefaults check; allowing"
        );
        return IdentityChangeOutcome::default();
    };
    let consumers = affected_consumers(client, self_key, Reach::DefaultsUsers).await;
    let acked = acknowledged(new_annotations);
    let error = api::validate::detect_repository_identity_change(
        old_defaults,
        new_defaults,
        acked,
        &consumers,
    );
    IdentityChangeOutcome { error, consumers }
}

/// Check whether an UPDATE changes the name kopia records this repository's
/// policies under (`backend.kopiaServer.snapshotIdentity` or `login`, see
/// [`api::validate::recorded_names_change`]). Same LIST, same acknowledgement and
/// same fail-open posture as [`check_repository_identity_change`]; the LIST only
/// happens when the names do change.
pub async fn check_recorded_names_change(
    client: Option<&Client>,
    self_key: &str,
    old: &Backend,
    new: &Backend,
    new_annotations: Option<&BTreeMap<String, String>>,
) -> IdentityChangeOutcome {
    if !api::validate::recorded_names_change(old, new) {
        return IdentityChangeOutcome::default();
    }
    let Some(client) = client else {
        tracing::warn!(
            repo = self_key,
            "no Kubernetes client for the snapshotIdentity/login check; allowing"
        );
        return IdentityChangeOutcome::default();
    };
    let consumers = affected_consumers(client, self_key, Reach::Everyone).await;
    let acked = acknowledged(new_annotations);
    let error = api::validate::detect_recorded_names_change(old, new, acked, &consumers);
    IdentityChangeOutcome { error, consumers }
}

/// The parts of a repository spec that decide its policies' kopia identities.
#[derive(Clone, Copy)]
pub(crate) struct IdentityInputs<'a> {
    pub(crate) defaults: Option<&'a IdentityDefaults>,
    pub(crate) backend: &'a Backend,
}

/// The admission-handler form of [`check_repository_identity_change`] and
/// [`check_recorded_names_change`], shared by the `Repository` and
/// `ClusterRepository` UPDATE paths: builds the edited repository's own key from
/// `kind`/`name`/`namespace` (`""` for a `ClusterRepository`), runs both guards,
/// and maps the outcomes to
/// - `Err(AdmissionError::Invalid)`, with every denial, when an unacknowledged
///   change would re-identify consumers with history;
/// - one warning per change that was acknowledged (non-empty consumers with no
///   error implies the ack annotation was present), naming what was just
///   re-identified;
/// - no warning otherwise (no change, no affected consumer, or degraded to allow).
pub(crate) async fn guard_repository_identity_edit(
    client: Option<&Client>,
    kind: RepositoryKind,
    name: &str,
    namespace: &str,
    old: IdentityInputs<'_>,
    new: IdentityInputs<'_>,
    annotations: Option<&BTreeMap<String, String>>,
) -> Result<Vec<String>, AdmissionError> {
    let self_key = crate::identity_collision::repo_key(
        &RepositoryRef {
            kind,
            name: name.to_string(),
            namespace: None,
        },
        namespace,
    );
    let defaults = check_repository_identity_change(
        client,
        &self_key,
        old.defaults,
        new.defaults,
        annotations,
    )
    .await;
    let recorded =
        check_recorded_names_change(client, &self_key, old.backend, new.backend, annotations).await;

    let mut errs = Vec::new();
    let mut warnings = Vec::new();
    for (what, outcome) in [
        ("identityDefaults", defaults),
        ("kopiaServer snapshotIdentity/login", recorded),
    ] {
        match outcome.error {
            Some(err) => errs.push(err),
            None if outcome.consumers.is_empty() => {}
            None => warnings.push(format!(
                "{what} change acknowledged: this re-identifies {}",
                api::error::describe_identity_change_consumers(&outcome.consumers)
            )),
        }
    }
    if errs.is_empty() {
        Ok(warnings)
    } else {
        Err(AdmissionError::Invalid(errs))
    }
}

#[cfg(test)]
mod tests;
