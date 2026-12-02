//! The repository password Secret: its reference, its recorded version, and
//! reading its value for in-process kopia.

use super::*;

use kopiur_api::common::Encryption;

/// Default key within the encryption password Secret when unset.
pub const DEFAULT_PASSWORD_KEY: &str = kopiur_api::creds::KOPIA_PASSWORD_ENV;

/// The credentials a mover Job needs, sourced from a repository's
/// `encryption.passwordSecretRef`. The Secret is mounted as env (`envFrom`), so
/// here we only need its name; the key resolution is documented for callers that
/// read the password in-process.
#[derive(Debug, Clone)]
pub struct RepoCredentials {
    /// Secret name holding `KOPIA_PASSWORD` (+ optional backend creds).
    pub secret_name: String,
    /// The key within the Secret holding the repository password.
    pub password_key: String,
    /// Optional explicit namespace (cluster-scoped repos require it).
    pub namespace: Option<String>,
}

/// Resolve the credentials Secret reference from a repository's encryption block.
pub fn repo_credentials(enc: &Encryption) -> RepoCredentials {
    let r = &enc.password_secret_ref;
    RepoCredentials {
        secret_name: r.name.clone(),
        password_key: kopiur_api::creds::password_secret_key(enc).to_string(),
        namespace: r.namespace.clone(),
    }
}

/// The `resourceVersion` of Secret `namespace/name`, or `None` when it does not
/// exist (or carries no version). A metadata GET: the payload stays off the
/// wire. Used by the mover-bootstrap path to record which revision of the
/// password Secret a connect was made with.
pub async fn secret_resource_version(
    client: &kube::Client,
    namespace: &str,
    name: &str,
) -> Result<Option<String>> {
    use k8s_openapi::api::core::v1::Secret;
    let api: Api<Secret> = Api::namespaced(client.clone(), namespace);
    Ok(api
        .get_metadata_opt(name)
        .await?
        .and_then(|meta| meta.metadata.resource_version)
        .filter(|version| !version.is_empty()))
}

/// What a steady-state pass knows about a mover-bootstrapped repository's
/// recorded credential version, for [`credential_version_backfill`].
pub struct CredentialRecord<'a> {
    /// `status.phase`.
    pub phase: Option<&'a kopiur_api::RepositoryPhase>,
    /// `status.observedGeneration`.
    pub observed_generation: Option<i64>,
    /// `metadata.generation`.
    pub generation: Option<i64>,
    /// `status.resolvedCredentialVersion`.
    pub recorded_version: Option<&'a str>,
}

/// The credential version to backfill onto a mover-bootstrapped repository, or
/// `None` when none is due ([`crate::io::credential_backfill_due`]) or the password
/// Secret cannot be read right now.
///
/// Best-effort: a failed read is logged and retried on the next steady-state
/// pass. It never fails the reconcile, because the version is a record of a
/// connect that already succeeded, not an input to one.
pub async fn credential_version_backfill(
    client: &kube::Client,
    record: CredentialRecord<'_>,
    secret_namespace: &str,
    secret_name: &str,
) -> Option<String> {
    if !crate::io::credential_backfill_due(
        record.phase,
        record.observed_generation,
        record.generation,
        record.recorded_version,
    ) {
        return None;
    }
    match secret_resource_version(client, secret_namespace, secret_name).await {
        Ok(version) => version,
        Err(e) => {
            tracing::warn!(
                secret = %format!("{secret_namespace}/{secret_name}"),
                error = %e,
                "could not read the password Secret to record its version; will retry"
            );
            None
        }
    }
}

/// Read the repository password value from its Secret (used by the in-process
/// kopia path for filesystem repos — connect/create/status/snapshot list).
pub async fn read_repo_password(
    client: &kube::Client,
    namespace: &str,
    creds: &RepoCredentials,
) -> Result<String> {
    Ok(read_repo_credential(client, namespace, creds).await?.0)
}

/// Read the repository password value AND the password Secret's `resourceVersion`.
///
/// The `resourceVersion` lets the in-process filesystem reconciler detect a Secret
/// *content* change after a terminal failure: such an edit does not bump the CR's
/// `metadata.generation`, so the generation-keyed hard-stop
/// ([`crate::io::apply::terminal_gate_holds`]) also compares this version to reopen the
/// gate when the credential is fixed.
/// (`resourceVersion` is always populated on a fetched object; defaults to `""`.)
pub async fn read_repo_credential(
    client: &kube::Client,
    namespace: &str,
    creds: &RepoCredentials,
) -> Result<(String, String)> {
    let ns = creds.namespace.as_deref().unwrap_or(namespace);
    crate::io::server::read_secret_key(client, ns, &creds.secret_name, &creds.password_key).await
}
