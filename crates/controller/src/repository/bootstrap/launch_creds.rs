//! The bootstrap launch's credential step and run identity, in that ORDER, for
//! both repository kinds (arbiter verdict CTL-C-1).
//!
//! The credential check runs BEFORE `io::ensure_mover_identity`: a bootstrap
//! that is going to fail on a missing Secret fails before any side effect, so it
//! mints no mover ServiceAccount or RoleBinding. (The namespaced `Repository`
//! used to mint them first; the `ClusterRepository` never did.)

use kopiur_api::backend::Backend;

use super::BootstrapScope;
use crate::error::Result;
use crate::io;
use crate::repository::shared::{CredsStep, RepoObject};

/// What the credential step hands the Job builder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LaunchCreds {
    /// The repository's own Secret names, loaded VERBATIM via `envFrom`.
    pub names: Vec<String>,
    /// The password Secret's `resourceVersion`, read BEFORE the Job exists so it
    /// is never newer than what the Job's pod loads. Stamped on the Job; a
    /// successful result records it as `status.resolvedCredentialVersion` (#798).
    pub version: Option<String>,
}

/// Verify the credential Secret(s) the bootstrap mover loads via `envFrom`, in
/// the namespace it will actually run in, per the kind's [`CredsStep`].
///
/// Without this the Job launches against a Secret that isn't there, its pod
/// wedges in `CreateContainerConfigError` until the bootstrap deadline, and the
/// failure surfaces as a generic "mover pod crashed or never scheduled" —
/// naming neither the Secret nor the namespace.
pub(crate) async fn launch_credentials<R: RepoObject>(
    s: BootstrapScope<'_, R>,
    owner: &k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference,
) -> Result<LaunchCreds> {
    let BootstrapScope {
        ctx,
        repo,
        name,
        job_ns,
        ..
    } = s;
    let route = repo.any().route()?;
    let credentials = route.credentials();
    let password = credentials.password();
    let version = io::secret_resource_version(&ctx.client, job_ns, &password.name).await?;
    let names = match R::CREDS_STEP {
        // The bootstrap Job runs in the Repository's own namespace, where its
        // Secret already lives — so it never needs projection (projection is a
        // consumer-side opt-in on SnapshotPolicy/Restore/Maintenance, not on the
        // repository). `resolve_mover_creds` still reaps stale projected
        // `<name>-bootstrap-creds-N` copies an earlier version left behind.
        CredsStep::ResolveAndReapPrefix => {
            let refs = credentials.secret_refs(repo.referrer_ns());
            let creds_names: Vec<String> = refs.iter().map(|r| r.name.clone()).collect();
            io::resolve_mover_creds(
                &ctx.client,
                job_ns,
                &io::CredsPrefix::bootstrap(name),
                owner,
                &refs,
                false, // consumer opt-in: never project on the bootstrap path
                false, // owner allow: irrelevant on the same-namespace bootstrap path
                &io::CredsContext {
                    secret_names: &creds_names,
                    repo_kind: R::KIND_STR,
                    repo_name: name,
                    repo_secret_namespace: password.namespace.as_deref(),
                },
            )
            .await?
            .names
        }
        // The cluster-scoped Job namespace never held projected copies: a
        // presence check only. That matters more now that `job_ns` can be
        // DEFAULTED (#232): if the Secret lives somewhere else, say so.
        CredsStep::PresenceOnly => {
            let refs = credentials.secret_refs(None);
            let creds_names: Vec<String> = refs.into_iter().map(|r| r.name).collect();
            io::ensure_creds_present(
                &ctx.client,
                job_ns,
                &io::CredsContext {
                    secret_names: &creds_names,
                    repo_kind: R::KIND_STR,
                    repo_name: name,
                    // The namespace the REFERENCE names, not the Job's. Passing
                    // the Job's namespace would make it tautologically equal and
                    // silence the cross-namespace branch of
                    // `missing_creds_message` — the branch that exists precisely
                    // to say "your ClusterRepository keeps that Secret in X, but
                    // the Job runs in Y".
                    repo_secret_namespace: password.namespace.as_deref(),
                },
            )
            .await?;
            creds_names
        }
    };
    Ok(LaunchCreds { names, version })
}

/// The credential step, THEN the bootstrap Job's run identity in `job_ns`: the
/// user's workload-identity SA (preflighted + bound to the mover role), or the
/// minted mover SA + RoleBinding (ADR §4.12) — never the operator SA. A SEEDING
/// bootstrap touches TWO backends in one pod, so both are offered: a workload
/// identity on either names the ServiceAccount the pod runs as, and the FIRST
/// backend that names one wins.
///
/// The pair is guaranteed to AGREE by the time we get here, by two different
/// enforcers. A BLOB seed is rejected at admission
/// (`validate_seed_blob_source` -> `validate_replication_auth`, which sees
/// the seed backend inline). A MIGRATE seed's source backend arrives via a
/// repository REFERENCE that admission cannot follow, so
/// `repo_seed::arm_migrate_seed` re-applies the same validator against the
/// RESOLVED source and parks on `Seeded=False`/`SeedSourceAuthConflict`
/// instead of launching — a disagreeing pair therefore never reaches this
/// line, rather than silently running as this repository's identity (#380).
pub(crate) async fn creds_then_identity<R: RepoObject>(
    s: BootstrapScope<'_, R>,
    owner: &k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference,
    seed_source_backend: Option<&Backend>,
) -> Result<(LaunchCreds, io::MoverRunIdentity)> {
    let creds = launch_credentials(s, owner).await?;
    let identity_backends: Vec<&Backend> = match seed_source_backend {
        Some(source) => vec![s.backend, source],
        None => vec![s.backend],
    };
    let mover_identity = io::ensure_mover_identity(
        &s.ctx.client,
        s.job_ns,
        &identity_backends,
        s.ctx.mover_service_account.as_deref(),
        s.ctx.mover_role_kind.as_str(),
        &s.ctx.mover_clusterrole,
    )
    .await?;
    Ok((creds, mover_identity))
}
