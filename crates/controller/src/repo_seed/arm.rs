//! Arming a seed: resolving everything a seeding bootstrap Job needs (blob or
//! migrate mode), or deciding to park; and reaping the projected source
//! credentials afterwards.

use k8s_openapi::api::core::v1::EnvVar;
use kube::api::Api;

use kopiur_api::StorageOnlyConsumer;
use kopiur_api::backend::Backend;
use kopiur_api::common::RepositoryRef;
use kopiur_api::seed::{SeedMode, SeedSource, SeedSpec};
use kopiur_mover::jobs::VolumeMountSpec;
use kopiur_mover::repo_meta::{
    filesystem_repo_mount_source, filesystem_repo_path, filesystem_repo_volume,
};
use kopiur_mover::workspec::SeedOpSpec;

use super::context::{ArmedSeed, SeedArming, SeedContext, SeedPark, SeedSourceRepository};
use super::messages::{
    bare_path_seed_source_message, migrate_source_backend_park, waiting_for_seed_source_message,
};
use super::plan::seed_op_for;
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io::{self, ResolvedRepository};
use crate::jobs::CredsEnvFrom;

/// Resolve everything a seeding bootstrap Job needs, or decide to park.
///
/// The IO half of the arming pass, shared by both repository kinds:
///
/// 1. blob mode — resolve the seed backend's `tls.caBundleRef` (every kopia
///    invocation carries its CA inline) and verify its credential Secret is in
///    the Job's namespace, loaded under `KOPIUR_SEED_`;
/// 2. migrate mode — resolve the source repository CR, gate on it being
///    `Ready`, resolve (and optionally project) its credential Secrets under
///    `KOPIUR_SEED_`, and put its kopia password on
///    `KOPIUR_SEED_KOPIA_PASSWORD`;
/// 3. either mode — mount a filesystem source's volume in the Job's spare
///    volume slot.
///
/// `resume` comes from the durable seed-attempt marker and nothing else (see
/// `kopiur_api::seed::seed_resume`); it is threaded through rather than
/// re-derived here so the decision has exactly one home.
pub(crate) async fn arm_seed(
    ctx: &Context,
    seed: Option<&SeedSpec>,
    armed: bool,
    resume: bool,
    sctx: &SeedContext<'_>,
) -> Result<SeedArming> {
    let Some(seed) = seed.filter(|_| armed) else {
        return Ok(SeedArming::NotArmed);
    };
    // Defensive re-validation — one validator, two callers (the admission
    // webhook and here). A seeding bootstrap is the one bootstrap that WRITES
    // to a second repository, so a CR that reached etcd with the webhook
    // disabled (or downgraded, or bypassed) must not get there on the strength
    // of a rule nobody re-checked. Scoped to the seed rules and gated on
    // `spec.seed` being present, so it is a no-op for every repository that
    // predates #380.
    let errs = kopiur_api::validate::validate_repository_seed(
        Some(seed),
        sctx.repo_backend,
        sctx.repo_mode,
        sctx.repo_create,
        sctx.kind,
    );
    if let Some(first) = errs.into_iter().next() {
        return Err(Error::Validation(first.to_string()));
    }
    let source_description = seed.from.describe();
    match &seed.from {
        SeedSource::Backend(backend) => {
            let backend = Backend::from(backend.as_ref().clone());
            arm_blob_seed(ctx, seed, &backend, &source_description, sctx, resume).await
        }
        SeedSource::Repository(rref) => {
            arm_migrate_seed(ctx, seed, rref, &source_description, sctx, resume).await
        }
    }
}

/// Blob mode: a bare mirror backend, copied with `kopia repository sync-to`.
/// The mirror shares THIS repository's kopia password by construction (the copy
/// inherits its format), so only the STORAGE credentials ride the seed prefix.
async fn arm_blob_seed(
    ctx: &Context,
    seed: &SeedSpec,
    backend: &Backend,
    source_description: &str,
    sctx: &SeedContext<'_>,
    resume: bool,
) -> Result<SeedArming> {
    // The seed backend is inline on THIS CR, so its `tls.caBundleRef` resolves
    // against the same namespace the repository's own backend does.
    let ca_bundle_pem = io::resolve_backend_ca(
        &ctx.client,
        backend,
        sctx.ca_referrer_ns,
        ctx.operator_namespace.as_deref(),
    )
    .await?;
    // Static credentials must already co-reside with the Job (`envFrom` is
    // namespace-local, and admission enforces the co-residency rule); a
    // workload-identity or filesystem source carries none.
    let mut creds = Vec::new();
    if let Some(secret) = io::backend_auth_secret_ref(backend) {
        let names = [secret.name.clone()];
        io::ensure_creds_present(
            &ctx.client,
            sctx.job_ns,
            &io::CredsContext {
                secret_names: &names,
                repo_kind: "spec.seed source backend",
                repo_name: sctx.name,
                repo_secret_namespace: secret.namespace.as_deref(),
            },
        )
        .await?;
        creds.push(CredsEnvFrom::prefixed(
            secret.name.clone(),
            kopiur_api::creds::SEED_ENV_PREFIX,
        ));
    }
    let Some(op) = seed_op_for(seed, ca_bundle_pem, None, resume)? else {
        return Err(Error::Invariant(
            "blob seed produced no mover payload (a kopiur bug)".into(),
        ));
    };
    Ok(SeedArming::Armed(Box::new(ArmedSeed {
        op,
        mode: SeedMode::Blob,
        source_description: source_description.to_string(),
        creds,
        extra_env: Vec::new(),
        source_volume: seed_source_volume(backend),
        source_backend: backend.clone(),
        projected: 0,
    })))
}

/// Migrate mode: another repository CR, copied with `kopia snapshot migrate`.
/// Two independently-encrypted repositories, so the source needs its OWN kopia
/// password (`KOPIUR_SEED_KOPIA_PASSWORD`) on top of its storage credentials.
async fn arm_migrate_seed(
    ctx: &Context,
    seed: &SeedSpec,
    rref: &RepositoryRef,
    source_description: &str,
    sctx: &SeedContext<'_>,
    resume: bool,
) -> Result<SeedArming> {
    // Missing and not-Ready are ONE park, deliberately: both are "the source is
    // not usable yet", both clear the same way, and a repository that is being
    // applied alongside this one passes through the first on its way to the
    // second.
    // Tenancy (#677): a namespaced Repository seeding from a ClusterRepository is
    // a consumer of it (the same gate admission applies to
    // `spec.seed.from.repository`); a cluster-scoped seeder is not gated.
    if let Some(consumer_ns) = sctx.ca_referrer_ns {
        match io::ensure_consumer_tenancy(ctx, rref, consumer_ns).await {
            Ok(()) => {}
            Err(Error::MissingDependency(_)) => {
                return Ok(SeedArming::Park(SeedPark::source_not_usable(
                    waiting_for_seed_source_message(source_description, "it does not exist (yet)"),
                )));
            }
            Err(e) => return Err(e),
        }
    }
    let consumer = StorageOnlyConsumer::SeedSource;
    let source_ns = sctx.source_default_ns;
    let source = match io::resolve_storage_repository_cached(ctx, consumer, rref, source_ns).await {
        Ok(s) => s,
        // Behind a kopia server. Parked like any other unusable source, so the
        // reason shows on the repository's status.
        Err(Error::ServerRepositoryRefused(why)) => {
            return Ok(SeedArming::Park(SeedPark::source_not_usable(
                why.to_string(),
            )));
        }
        Err(Error::MissingDependency(_)) => {
            return Ok(SeedArming::Park(SeedPark::source_not_usable(
                waiting_for_seed_source_message(source_description, "it does not exist (yet)"),
            )));
        }
        Err(e) => return Err(e),
    };
    // #689: a SUSPENDED source repository is not usable either — suspend
    // pauses all work against it, seeding reads included.
    match io::repository_availability_cached(ctx, rref, sctx.source_default_ns).await? {
        io::RepositoryAvailability::Available => {}
        io::RepositoryAvailability::NotReady => {
            return Ok(SeedArming::Park(SeedPark::source_not_usable(
                waiting_for_seed_source_message(source_description, "it is not Ready"),
            )));
        }
        io::RepositoryAvailability::Suspended => {
            return Ok(SeedArming::Park(SeedPark::source_not_usable(
                waiting_for_seed_source_message(
                    source_description,
                    "it is suspended (spec.suspend: true); unsuspend it to seed from it",
                ),
            )));
        }
    }
    // The one bare-path arm admission cannot see: it would have to read the
    // SOURCE CR to know its backend shape.
    if let Some(path) = filesystem_repo_path(&source.backend)
        && filesystem_repo_mount_source(&source.backend).is_none()
    {
        return Ok(SeedArming::Park(SeedPark::source_not_usable(
            bare_path_seed_source_message(source_description, &path),
        )));
    }
    // The three rules admission enforces on a BLOB seed but cannot reach
    // through a repository REFERENCE: same storage, a shared in-pod filesystem
    // path, and a credential pairing that cannot share one pod. Decided by one
    // pure function so the gate row each refusal parks on is testable.
    if let Some(park) =
        migrate_source_backend_park(source_description, sctx.repo_backend, &source.backend)
    {
        return Ok(SeedArming::Park(park));
    }
    let consumer_enabled = seed
        .credential_projection
        .as_ref()
        .is_some_and(|p| p.enabled);
    let creds = io::resolve_mover_creds_for(
        &ctx.client,
        sctx.job_ns,
        &io::CredsPrefix::seed(sctx.name),
        &sctx.owner,
        &source,
        consumer_enabled,
        rref.kind.kind_str(),
        &rref.name,
    )
    .await?;
    // Belt-and-braces before launching a Job that would otherwise hang on a
    // missing-Secret `envFrom` (the resolved names: verbatim, or the projected
    // copies' names when projection renamed them).
    io::ensure_creds_present(
        &ctx.client,
        sctx.job_ns,
        &io::CredsContext {
            secret_names: &creds.names,
            repo_kind: rref.kind.kind_str(),
            repo_name: &rref.name,
            repo_secret_namespace: source
                .direct()?
                .encryption()
                .password_secret_ref
                .namespace
                .as_deref(),
        },
    )
    .await?;
    let extra_env = vec![seed_password_env(&creds.names, &source)?];
    let source_repo = SeedSourceRepository {
        kind: rref.kind,
        name: &rref.name,
        repo: &source,
    };
    let Some(op) = seed_op_for(seed, None, Some(&source_repo), resume)? else {
        return Err(Error::Invariant(
            "migrate seed produced no mover payload (a kopiur bug)".into(),
        ));
    };
    let source_volume = seed_source_volume(&source.backend);
    Ok(SeedArming::Armed(Box::new(ArmedSeed {
        op,
        mode: SeedMode::Migrate,
        source_description: source_description.to_string(),
        creds: creds
            .names
            .into_iter()
            .map(|n| CredsEnvFrom::prefixed(n, kopiur_api::creds::SEED_ENV_PREFIX))
            .collect(),
        extra_env,
        source_volume,
        source_backend: source.backend.clone(),
        projected: creds.projected,
    })))
}

/// A filesystem seed source's volume, mounted read-only at its own path. Object
/// stores reach the backend over the network and mount nothing; a bare path
/// never reaches here (admission refuses it for a backend source, and
/// [`arm_migrate_seed`] parks on it for a repository source).
///
/// Read-only because seeding never writes to the source, in either mode —
/// `sync-to` pushes FROM the connected source, and `snapshot migrate` reads it.
fn seed_source_volume(backend: &Backend) -> Option<VolumeMountSpec> {
    // Derived from the access the mover connects the seed source with, never
    // a literal (see `RepositoryAccess`).
    filesystem_repo_volume(backend, SeedOpSpec::SOURCE_ACCESS)
}

/// **Pure.** The `KOPIUR_SEED_KOPIA_PASSWORD` Job env var: a
/// `valueFrom.secretKeyRef` on the RESOLVED source password Secret (the
/// projected copy's name when projection renamed it), so the plaintext never
/// rides the Job spec.
///
/// Index 0 is the password ref: `io::mover_creds_secret_refs` yields it FIRST
/// (order-stable, pinned by its own tests) and `resolve_mover_creds` preserves
/// ref order — the same contract `snapshot_replication::dest_password_ref`
/// relies on.
fn seed_password_env(resolved_names: &[String], source: &ResolvedRepository) -> Result<EnvVar> {
    let name = resolved_names.first().cloned().ok_or_else(|| {
        Error::Invariant("no seed source credential Secret was resolved (a kopiur bug)".into())
    })?;
    let storage = source.direct()?;
    let key = kopiur_api::creds::password_secret_key(storage.encryption());
    Ok(kopiur_mover::jobs::secret_key_env(
        kopiur_api::creds::SEED_KOPIA_PASSWORD_ENV,
        &name,
        key,
    ))
}

/// Reap the projected copies of a migrate seed's SOURCE credentials, once the
/// seeding Job can no longer read them (the seed finalized, either way).
///
/// Best-effort and idempotent, like every other projection reap: it runs
/// unconditionally on a finalized seed rather than only when projection was
/// opted in, so a copy left behind by a since-disabled opt-in is still cleaned
/// up. Never fails the reconcile.
pub(crate) async fn reap_seed_projection(
    ctx: &Context,
    job_ns: &str,
    repo_name: &str,
    owner_uid: &str,
) {
    let secrets: Api<k8s_openapi::api::core::v1::Secret> =
        Api::namespaced(ctx.client.clone(), job_ns);
    let prefix = io::CredsPrefix::seed(repo_name);
    let outcome = io::reap_projection(&secrets, &prefix, owner_uid, job_ns, "seed finished").await;
    if outcome.deleted > 0 {
        tracing::info!(
            repo = %repo_name,
            deleted = outcome.deleted,
            "reaped projected seed-source credential copies"
        );
    }
}
