//! Resolving the credential Secrets a mover Job loads via `envFrom`: the
//! fail-closed projection decision and the gated cross-namespace projection.

use super::*;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;

use kopiur_api::creds::{KOPIA_PASSWORD_ENV, RepositoryCredentials};
use kopiur_api::validate;

use crate::io::{CredsSecretRef, ResolvedRepository, apply};

// The placement rule and the §8 projection gate live in `kopiur-api`, so the
// browse data plane (`kopiur_ops::browse::resolve::session_creds`) places a
// Secret exactly as a backup's mover does (#893).
pub use kopiur_api::creds::{
    CredsPlacement, ProjectionDecision, ProjectionDenyReason, creds_placement, projection_decision,
};

/// A repository's resolved credential Secret names as `envFrom` entries, with
/// the password Secret keyed when `passwordSecretRef.key` is not
/// `KOPIA_PASSWORD` (#725), whichever password it is: the repository's own or a
/// kopia server login's. `names` is password-first, as [`resolve_mover_creds`]
/// returns it. The replication movers add their prefixed destination entries on
/// top (issue #200).
pub fn repo_creds(
    names: Vec<String>,
    credentials: &RepositoryCredentials<'_>,
) -> Vec<crate::jobs::CredsEnvFrom> {
    let key = Some(credentials.password_key()).filter(|key| *key != KOPIA_PASSWORD_ENV);
    let mut creds: Vec<_> = names
        .into_iter()
        .map(crate::jobs::CredsEnvFrom::plain)
        .collect();
    if let Some(password) = creds.first_mut() {
        *password = password.clone().with_password_key(key);
    }
    creds
}

/// [`repo_creds`] for storage kopia opens itself.
pub fn storage_creds(
    names: Vec<String>,
    encryption: &kopiur_api::common::Encryption,
) -> Vec<crate::jobs::CredsEnvFrom> {
    let credentials = RepositoryCredentials::EncryptionPassword {
        password: &encryption.password_secret_ref,
        storage: None,
    };
    repo_creds(names, &credentials)
}

/// The credential Secret names a mover Job should load via `envFrom`, plus how
/// many of them the operator actually projected (copied cross-namespace) this run.
#[derive(Debug)]
pub struct MoverCreds {
    /// Names to put in the Job's `envFrom`, in order.
    pub names: Vec<String>,
    /// How many `names` are freshly-projected cross-namespace copies (for the
    /// `kopiur_secrets_projected` metric). Same-namespace Secrets are not counted.
    pub projected: u64,
}

/// Resolve the credential Secret names a mover Job should load via `envFrom`,
/// handling both the self-managed default and gated cross-namespace projection
/// (ADR-0005 §8). Each ref is placed by the shared [`creds_placement`] rule,
/// which browse sessions follow too.
///
/// `owner` MUST be a namespaced CR living in `job_ns`: the projected copy
/// carries it as a controller ownerRef, and a cross-namespace (or
/// cluster-scoped) owner on a namespaced Secret is invalid — never GC'd, a
/// permanent credential leak. Every current caller passes the consuming CR
/// resident in `job_ns` (the cascade delete path, whose owner is the
/// repository CR, hardcodes projection off for exactly this reason).
///
/// `consumer_enabled` is the consumer opt-in (`credentialProjection.enabled` on the
/// `SnapshotPolicy`/`Restore`); `owner_allowed` is the repository-owner allow
/// (`ClusterRepository.credentialProjection.allowed`). Per-ref:
///
/// - **Same-namespace** (`src_ns == job_ns`, the common namespaced-`Repository`
///   layout): the Secret is already where the mover needs it. Verify it is present
///   and use its original name — no projection, no gate (there is nothing to copy
///   across a trust boundary). A missing one yields an actionable error.
/// - **Cross-namespace, consumer not opted in** (self-managed): the user is
///   expected to have placed a same-named Secret in `job_ns`; verify it as above.
/// - **Cross-namespace, consumer opted in** (a shared `ClusterRepository`):
///   projection is gated by [`projection_decision`] — it requires BOTH
///   `consumer_enabled` AND `owner_allowed`, else it **fails closed** with an
///   actionable [`Error::MissingDependency`] naming the unmet gate. When permitted, read the
///   source Secret and apply the **stable per-CR copy** (named
///   [`CredsPrefix::secret_name`], owned by `owner`) into `job_ns`. A missing
///   source Secret / unresolvable source namespace yields an actionable error; a
///   `403` on apply maps to the Helm RBAC toggle hint (degrade-not-crash —
///   projection needs cluster-wide `secrets` create/patch, the third gate).
///
/// Re-reading the source and re-applying on every run keeps the copy fresh, so
/// there is no drift to reconcile and no source-watch to maintain — and because
/// the name is stable, every run converges on ONE Secret per (CR, source)
/// instead of accumulating per-run copies (#231). Cleanup is uniform and
/// best-effort (never fails the run): trailing indices beyond the current
/// source set are always reaped first, and every ref this run does NOT project
/// (same-namespace, projection disabled, denied by the owner, unresolved
/// source) reaps its own stable copy BEFORE it verifies or refuses — so a
/// leftover plaintext copy never outlives the opt-in, the owner's allow, the
/// topology, or an in-progress migration.
#[allow(clippy::too_many_arguments)]
pub async fn resolve_mover_creds(
    client: &kube::Client,
    job_ns: &str,
    prefix: &CredsPrefix,
    owner: &OwnerReference,
    refs: &[CredsSecretRef],
    consumer_enabled: bool,
    owner_allowed: bool,
    ctx: &CredsContext<'_>,
) -> Result<MoverCreds> {
    let dst: Api<Secret> = Api::namespaced(client.clone(), job_ns);
    // Trailing indices beyond the current source set are stale regardless of
    // how each ref resolves below — reap them up front (best-effort), so even
    // a run that errors on verification still converges.
    shrink_trailing_copies(&dst, prefix, refs.len(), &owner.uid, job_ns).await;
    let mut names = Vec::with_capacity(refs.len());
    let mut projected = 0u64;
    for (idx, r) in refs.iter().enumerate() {
        // Every ref this run does not project reaps its own stable copy BEFORE
        // the verify, so a leftover plaintext copy never outlives the opt-in,
        // the topology, or an in-progress migration, even while this errors.
        let leftover = match creds_placement(
            r.namespace.as_deref(),
            job_ns,
            consumer_enabled,
            owner_allowed,
        ) {
            // Permitted: project the stable per-CR copy owned by the consuming CR.
            CredsPlacement::Project {
                source_namespace: src_ns,
            } => {
                names.push(
                    project_one_ref(client, &dst, job_ns, prefix, idx, owner, r, src_ns, ctx)
                        .await?,
                );
                projected += 1;
                continue;
            }
            // Consumer opted in, but the repository owner does not allow it:
            // fail closed (ADR-0005 §8). RBAC is the third gate, enforced at
            // apply time as a 403 → actionable error.
            // The copy from when the owner still allowed it is a plaintext
            // credential the owner has now revoked: reap it BEFORE refusing,
            // or it outlives the revocation for as long as this errors.
            CredsPlacement::Deny {
                source_namespace: src_ns,
            } => {
                let copy = prefix.secret_name(idx);
                reap_quietly(
                    &dst,
                    &copy,
                    &owner.uid,
                    job_ns,
                    "revoked (owner no longer allows)",
                )
                .await;
                return Err(Error::MissingDependency(projection_denied_message(
                    &r.name, src_ns, job_ns, ctx,
                )));
            }
            // Consumer opted in, but there is no source namespace to copy
            // from. A copy made while there was one is a leftover: reap it
            // before refusing, for the same reason.
            CredsPlacement::UnresolvedSource => {
                let copy = prefix.secret_name(idx);
                reap_quietly(
                    &dst,
                    &copy,
                    &owner.uid,
                    job_ns,
                    "leftover (source unresolved)",
                )
                .await;
                return Err(Error::MissingDependency(projection_unresolved_ns_message(
                    &r.name, ctx,
                )));
            }
            // Already in the mover's namespace (the common namespaced-Repository
            // case): nothing to copy across a trust boundary. A stable copy may
            // linger from an earlier cross-namespace layout (the topology
            // changed, not the opt-in).
            CredsPlacement::InPlace => "leftover (source is now same-namespace)",
            // Elsewhere (or unresolvable) and the consumer never opted in: the
            // user is expected to have placed the Secret in the mover namespace
            // themselves (e.g. a hand-copied ClusterRepository password). Never
            // silently project without opt-in; projection may have been on
            // earlier, so its copy is a leftover.
            CredsPlacement::SelfManaged => match r.namespace {
                Some(_) => "leftover (projection disabled)",
                None => "leftover (projection not in use)",
            },
        };
        reap_quietly(&dst, &prefix.secret_name(idx), &owner.uid, job_ns, leftover).await;
        // Presence-only verify: a metadata GET keeps the Secret payload off
        // the wire (#382 M2b).
        if dst.get_metadata_opt(&r.name).await?.is_none() {
            return Err(Error::MissingDependency(missing_creds_message(
                &r.name, job_ns, ctx,
            )));
        }
        names.push(r.name.clone());
    }
    Ok(MoverCreds { names, projected })
}

/// Project ONE credential source Secret to its stable per-CR name in `job_ns`.
///
/// Guarded against stable-name collisions: the pre-apply GET fails closed when
/// a different owner (or an unmanaged Secret) already holds the name — once a
/// collision exists, every later run of BOTH parties errors actionably instead
/// of force-SSA silently flipping the controller ownerRef back and forth. The
/// post-apply check re-verifies the object our own apply returned; it cannot
/// see a competing apply that lands after ours (the first-ever concurrent
/// write between two colliding CRs is an accepted residual race — the very
/// next run of the losing party trips the pre-apply guard), but it does catch
/// same-manager anomalies where the server did not honor our ownerRef.
#[allow(clippy::too_many_arguments)]
async fn project_one_ref(
    client: &kube::Client,
    dst: &Api<Secret>,
    job_ns: &str,
    prefix: &CredsPrefix,
    idx: usize,
    owner: &OwnerReference,
    r: &CredsSecretRef,
    src_ns: &str,
    ctx: &CredsContext<'_>,
) -> Result<String> {
    let proj_name = prefix.secret_name(idx);
    // Ownership pre-check needs metadata only (#382 M2b).
    let existing = dst.get_metadata_opt(&proj_name).await?;
    match projected_ownership(existing.as_ref().map(|s| &s.metadata), &owner.uid) {
        // Absent, or already ours: safe to (re-)apply.
        ProjectedOwnership::Free | ProjectedOwnership::OwnedBySelf => {}
        ProjectedOwnership::OwnedByOther(holder) => {
            return Err(Error::MissingDependency(projection_name_conflict_message(
                &proj_name, job_ns, holder, ctx,
            )));
        }
    }
    let src_api: Api<Secret> = Api::namespaced(client.clone(), src_ns);
    let src = src_api.get_opt(&r.name).await?.ok_or_else(|| {
        Error::MissingDependency(projection_source_missing_message(
            &r.name, src_ns, job_ns, ctx,
        ))
    })?;
    let secret =
        build_projected_secret(&proj_name, job_ns, owner.clone(), &src, chrono::Utc::now());
    let applied = apply(dst, &proj_name, &secret)
        .await
        .map_err(|e| map_projection_apply_error(e, &proj_name, job_ns))?;
    match projected_ownership(Some(&applied.metadata), &owner.uid) {
        ProjectedOwnership::OwnedBySelf => Ok(proj_name),
        // Unreachable for `Some(&applied)`, but the holder-`None` message
        // ("not managed by kopiur") is exactly right if it ever fires.
        ProjectedOwnership::Free => Err(Error::MissingDependency(
            projection_name_conflict_message(&proj_name, job_ns, None, ctx),
        )),
        ProjectedOwnership::OwnedByOther(holder) => Err(Error::MissingDependency(
            projection_name_conflict_message(&proj_name, job_ns, holder, ctx),
        )),
    }
}

/// Refuse a pod in `job_ns` any credentials for a `Repository` of another namespace that
/// is behind a kopia server ([`validate::validate_credentials_namespace`]). Asked where
/// every mover gets its credentials, and before that wherever it can be reported before
/// other work was done.
pub fn ensure_credentials_namespace(repo: &ResolvedRepository, job_ns: &str) -> Result<()> {
    let reference = kopiur_api::common::RepositoryRef {
        kind: repo.kind,
        name: repo.owner_ref.name.clone(),
        namespace: repo.repo_namespace.clone(),
    };
    validate::validate_credentials_namespace(&reference, &repo.backend, job_ns)
        .map_err(Error::ServerRepositoryRefused)
}

/// Resolve the mover Job's `envFrom` credential Secret names for a consumer run
/// (Snapshot/Restore/Maintenance) against a [`ResolvedRepository`]. Convenience over
/// [`resolve_mover_creds`] that derives the credential references (with their
/// source namespaces) and the [`CredsContext`] from the repository. `owner` is the
/// consuming CR's owner reference, applied to any projected Secret so GC reaps it
/// with that CR; `prefix` is that CR's stable [`CredsPrefix`], which names the
/// copy (one per CR + source, refreshed in place — never per run).
///
/// `consumer_enabled` is the consumer opt-in (`spec.credentialProjection.enabled` on
/// the `SnapshotPolicy`/`Restore`/`Maintenance`); the owner gate
/// (`ClusterRepository.credentialProjection.allowed`) is read from the resolved
/// repository (`repo.credential_projection_allowed`) — a namespaced `Repository`
/// reports `false`, which is harmless because its projection is always a
/// same-namespace no-op (ADR-0005 §8). `repo_kind`/`repo_name` only label the
/// actionable messages (a `Restore` may infer its repository from the source
/// config, so they are plain strings rather than a `RepositoryRef`).
#[allow(clippy::too_many_arguments)]
pub async fn resolve_mover_creds_for(
    client: &kube::Client,
    job_ns: &str,
    prefix: &CredsPrefix,
    owner: &OwnerReference,
    repo: &ResolvedRepository,
    consumer_enabled: bool,
    repo_kind: &str,
    repo_name: &str,
) -> Result<MoverCreds> {
    ensure_credentials_namespace(repo, job_ns)?;
    let route = repo.route()?;
    let credentials = route.credentials();
    let refs = credentials.secret_refs(repo.repo_namespace.as_deref());
    let names: Vec<String> = refs.iter().map(|r| r.name.clone()).collect();
    let ctx = CredsContext {
        secret_names: &names,
        repo_kind,
        repo_name,
        repo_secret_namespace: credentials.password().namespace.as_deref(),
    };
    resolve_mover_creds(
        client,
        job_ns,
        prefix,
        owner,
        &refs,
        consumer_enabled,
        repo.credential_projection_allowed,
        &ctx,
    )
    .await
}

/// Actionable message when a cross-namespace credential projection is denied by the
/// fail-closed §8 gate: the consumer opted in, but the repository owner has not
/// allowed it. That is the only denial that reaches here, since a consumer that
/// did not opt in is self-managed ([`CredsPlacement::SelfManaged`]), never
/// denied ([`CredsPlacement::Deny`] carries no other reason). Names the Secret +
/// namespaces and both fixes. The what/why/fix rule.
pub(super) fn projection_denied_message(
    secret: &str,
    src_ns: &str,
    job_ns: &str,
    ctx: &CredsContext,
) -> String {
    format!(
        "cannot copy Secret `{secret}` from `{src_ns}` to the mover namespace `{job_ns}`: the \
         ClusterRepository owner has not allowed credential projection ({kind} `{name}`). \
         Fix: ask the repository owner to set `credentialProjection.allowed: true` on the \
         ClusterRepository, or turn `spec.credentialProjection.enabled` off on this \
         SnapshotPolicy/Restore and create the Secret in the mover namespace yourself.",
        kind = ctx.repo_kind,
        name = ctx.repo_name,
    )
}

/// Actionable message when projection cannot read a source Secret because its
/// source namespace is unresolvable (a `ClusterRepository` reference that omits
/// `namespace`). The what/why/fix rule (ADR §4.12).
pub(super) fn projection_unresolved_ns_message(secret: &str, ctx: &CredsContext) -> String {
    format!(
        "credential Secret `{secret}` for {kind} `{name}` has no resolvable source namespace, so \
         it cannot be copied. Fix: set an explicit `namespace` on the Secret reference, or \
         disable `spec.credentialProjection` and create the Secret in each mover namespace.",
        kind = ctx.repo_kind,
        name = ctx.repo_name,
    )
}

/// Actionable message when projection is enabled but the *source* Secret is absent
/// from its source namespace (so there is nothing to copy). The what/why/fix rule.
pub(super) fn projection_source_missing_message(
    secret: &str,
    src_ns: &str,
    job_ns: &str,
    ctx: &CredsContext,
) -> String {
    format!(
        "credential Secret `{secret}` for {kind} `{name}` not found in `{src_ns}`, so it cannot \
         be copied to `{job_ns}`. Fix: create Secret `{secret}` in `{src_ns}` with the \
         repository credentials (e.g. `KOPIA_PASSWORD` and backend keys).",
        kind = ctx.repo_kind,
        name = ctx.repo_name,
    )
}

/// Map a credential-projection apply failure to an actionable error. A `403`
/// means the operator lacks the cluster-wide `secrets` create/patch RBAC that
/// projection requires; point the admin at the Helm toggle that grants it.
/// Other errors pass through unchanged. Transient (re-driven once RBAC is fixed).
pub(super) fn map_projection_apply_error(e: Error, proj_name: &str, job_ns: &str) -> Error {
    if let Error::Kube(kube::Error::Api(resp)) = &e
        && resp.code == 403
    {
        return Error::MissingDependency(format!(
            "the operator may not write the projected credentials Secret `{proj_name}` in \
             namespace `{job_ns}` (HTTP 403). Fix: set `{flag}: true` in the Helm chart, or \
             disable `spec.credentialProjection` and create the Secret in `{job_ns}` yourself.",
            flag = crate::consts::CREDENTIAL_PROJECTION_FLAG,
        ));
    }
    e
}
