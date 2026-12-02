//! The `Replicate` flow (ADR-0005 §13(d)): repository-level blob mirroring via
//! `kopia repository sync-to`.

use kopiur_kopia::{ConnectSpec, KopiaClient};
use tracing::{error, info};

use kopiur_mover::credentials;
use kopiur_mover::error::{KopiaOp, MoverError, Result};
use kopiur_mover::status::{patch_target_status, replicate_failed_body, replicate_ok_body};
use kopiur_mover::workspec::{self, MoverWorkSpec, ReplicateOp, RepositoryAccess};

use crate::flow::connect::{connect_and_throttle, credential_staging_dir};

/// Drive a `Replicate` run (ADR-0005 §13(d)): connect to the *source* repository,
/// then `kopia repository sync-to <destination>` to mirror its blobs to the
/// destination backend. PATCHes the `RepositoryReplication` `.status`. Owns its own
/// connect lifecycle like maintenance. Returns an error (non-zero exit → Job
/// `Failed`) when a kopia call fails.
pub(crate) async fn run_replicate_flow(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    op: &ReplicateOp,
    connect: &ConnectSpec,
) -> Result<()> {
    info!(
        source_backend = spec.repository.kind_str(),
        destination_backend = op.destination.kind_str(),
        replication = %spec.target_ref.name,
        "replicating repository"
    );
    // Connect to the source first (this pod is the only place with repo access for
    // object stores — the same rationale as maintenance/verify).
    // Connect AND cap, as one operation: the source repository's own cap goes on
    // the connection `repository sync-to` reads through — a whole-repository blob
    // mirror is the single heaviest read this flow performs, and the source is
    // often the link the user capped.
    if let Err(e) = connect_and_throttle(
        client,
        connect,
        spec.cache,
        &spec.throttle,
        RepositoryAccess::ReadWrite,
    )
    .await
    {
        return replicate_terminal(
            &spec.target_ref,
            e.into_mover_error(KopiaOp::ReplicateConnect),
        )
        .await;
    }

    // The destination's credentials arrive under the KOPIUR_DEST_ env prefix so they
    // never collide with the source's identically named ones (issue #200). Read them
    // back prefixed: file-based dest creds (SFTP key / GCS JSON / rclone) are staged
    // from the prefixed env into a *separate* dir; the ambient-chain hints of a
    // workload-identity destination stay UNPREFIXED because they belong to the pod's
    // ServiceAccount, not to a credential Secret.
    let raw_env = |key: &str| std::env::var(key).ok();
    let mut dest = op.destination.to_connect_spec();
    if let Err(e) =
        credentials::materialize_with(&mut dest, &credential_staging_dir().join("dest"), &|key| {
            credentials::dest_materialize_lookup(key, &raw_env)
        })
    {
        // The CredentialWrite/CredentialStagingDir variants already name the env
        // key, path, and fix — propagate them untouched.
        return replicate_terminal(&spec.target_ref, e).await;
    }

    // Direct-env destinations (S3/Azure/B2/WebDAV): remap the destination backend's
    // credential vars from their prefixed copies for the sync-to subprocess only,
    // unsetting any the destination does not set so a source credential cannot leak.
    let dest_env = credentials::dest_env_overlay(&dest, &raw_env);

    if let Err(e) = client
        .repository_sync_to_with_env(&dest, &op.sync_options(), &dest_env)
        .await
    {
        let err = MoverError::Kopia {
            op: KopiaOp::RepositorySyncTo,
            source: e,
        };
        return replicate_terminal(&spec.target_ref, err).await;
    }

    patch_target_status(
        &spec.target_ref,
        &replicate_ok_body(op.destination.kind_str(), &chrono::Utc::now()),
    )
    .await;
    info!(
        destination = op.destination.kind_str(),
        "replication succeeded"
    );
    Ok(())
}

/// A terminal replication failure: PATCH `err`'s own `Display` (which names
/// the failing op) onto the `RepositoryReplication`, log it at error level with
/// its class, and return it so the Job fails.
async fn replicate_terminal(target: &workspec::TargetRef, err: MoverError) -> Result<()> {
    patch_target_status(target, &replicate_failed_body(&err.to_string())).await;
    error!(class = %err.kopia_class(), "{err}");
    Err(err)
}
