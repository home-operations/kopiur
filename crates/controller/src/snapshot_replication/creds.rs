//! Both repositories' credentials for the migrate Job: projection and the
//! destination password env.

use crate::context::Context;
use crate::error::{Error, Result};
use crate::io::{self, ResolvedRepository};
use crate::jobs::{self};
use kopiur_api::SnapshotReplication;
use kopiur_api::common::Encryption;

use super::projection_enabled;

/// Resolve BOTH repositories' mover credentials (projecting when opted-in),
/// verify presence, and assemble the Job's `envFrom` set plus the destination
/// password `extra_env`.
pub(super) async fn resolve_srepl_creds(
    ctx: &Context,
    namespace: &str,
    cr_name: &str,
    repl: &SnapshotReplication,
    source: &ResolvedRepository,
    dest: &ResolvedRepository,
) -> Result<(
    Vec<jobs::CredsEnvFrom>,
    Vec<k8s_openapi::api::core::v1::EnvVar>,
)> {
    let owner = io::owner_ref_for(repl, "SnapshotReplication")?;
    let consumer_enabled = projection_enabled(repl);
    let src_creds = io::resolve_mover_creds_for(
        &ctx.client,
        namespace,
        &io::CredsPrefix::snapshot_replication_src(cr_name),
        &owner,
        source,
        consumer_enabled,
        repl.spec.source_ref.kind.kind_str(),
        &repl.spec.source_ref.name,
    )
    .await?;
    let dst_creds = io::resolve_mover_creds_for(
        &ctx.client,
        namespace,
        &io::CredsPrefix::snapshot_replication_dst(cr_name),
        &owner,
        dest,
        consumer_enabled,
        repl.spec.destination_ref.kind.kind_str(),
        &repl.spec.destination_ref.name,
    )
    .await?;
    let projected = src_creds.projected + dst_creds.projected;
    if projected > 0 {
        ctx.metrics.inc_secrets_projected(namespace, projected);
    }
    // Belt-and-braces: verify the RESOLVED names (verbatim or projected) exist
    // in the Job's namespace before launching a Job that would otherwise hang
    // on a missing-Secret `envFrom`.
    for (creds, repo_ref, repo) in [
        (&src_creds, &repl.spec.source_ref, source),
        (&dst_creds, &repl.spec.destination_ref, dest),
    ] {
        let storage = repo.direct()?;
        let creds_ctx = io::CredsContext {
            secret_names: &creds.names,
            repo_kind: repo_ref.kind.kind_str(),
            repo_name: &repo_ref.name,
            repo_secret_namespace: storage
                .encryption()
                .password_secret_ref
                .namespace
                .as_deref(),
        };
        io::ensure_creds_present(&ctx.client, namespace, &creds_ctx).await?;
    }
    // The destination's kopia password rides a dedicated env var
    // (`KOPIUR_DEST_KOPIA_PASSWORD`) via valueFrom on the RESOLVED Secret —
    // when projection renamed the Secret, the projected copy's name.
    let (pw_name, pw_key) = dest_password_ref(&dst_creds.names, dest.direct()?.encryption())?;
    let extra_env = vec![dest_password_env(&pw_name, &pw_key)];
    Ok((
        snapshot_replication_creds_env_from(
            src_creds.names,
            source.direct()?.encryption(),
            dst_creds.names,
        ),
        extra_env,
    ))
}

/// Assemble the mover's `envFrom` credential set: the SOURCE repository's
/// Secrets verbatim (kopia reads the plain names at connect), plus EVERY
/// destination Secret under the
/// [`DEST_ENV_PREFIX`](kopiur_api::creds::DEST_ENV_PREFIX) so its keys can't
/// collide with the source's identically named ones. The destination entries
/// are appended WITHOUT deduping against the source: a Secret referenced by
/// both sides is loaded twice — once plain for the source, once prefixed for
/// the destination — because kopia reads the two copies under different
/// env-var names (the `RepositoryReplication` loaded-twice contract, #200).
pub(super) fn snapshot_replication_creds_env_from(
    source_names: Vec<String>,
    source_encryption: &Encryption,
    dest_names: Vec<String>,
) -> Vec<jobs::CredsEnvFrom> {
    let mut creds = io::storage_creds(source_names, source_encryption);
    creds.extend(
        dest_names
            .into_iter()
            .map(|n| jobs::CredsEnvFrom::prefixed(n, kopiur_api::creds::DEST_ENV_PREFIX)),
    );
    creds
}

/// **Pure.** The `(name, key)` of the destination password Secret AS THE JOB
/// LOADS IT: `resolved_names[0]` — [`io::mover_creds_secret_refs`] yields the
/// encryption-password ref FIRST (order-stable, pinned by its tests) and
/// `resolve_mover_creds` preserves ref order, so index 0 is the password
/// Secret's resolved name, which is the PROJECTED copy's name whenever
/// projection renamed it (the copy carries the same keys verbatim). The key is
/// the spec's `passwordSecretRef.key`, defaulting to `KOPIA_PASSWORD`
/// ([`kopiur_api::creds::password_secret_key`]).
pub(super) fn dest_password_ref(
    resolved_names: &[String],
    encryption: &Encryption,
) -> Result<(String, String)> {
    let name = resolved_names.first().cloned().ok_or_else(|| {
        Error::Invariant("no destination credential Secret was resolved (a kopiur bug)".into())
    })?;
    let key = kopiur_api::creds::password_secret_key(encryption).to_string();
    Ok((name, key))
}

/// **Pure.** The `KOPIUR_DEST_KOPIA_PASSWORD` Job env var: a
/// `valueFrom.secretKeyRef` on the resolved destination password Secret, so
/// the plaintext never rides the Job spec.
pub(super) fn dest_password_env(name: &str, key: &str) -> k8s_openapi::api::core::v1::EnvVar {
    kopiur_mover::jobs::secret_key_env(kopiur_api::creds::DEST_KOPIA_PASSWORD_ENV, name, key)
}
