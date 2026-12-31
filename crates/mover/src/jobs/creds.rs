//! Credential `Secret`s delivered to a mover pod: the `envFrom` entries
//! ([`CredsEnvFrom`]) and the explicit custom-key password env vars.

use super::secret_key_env;

/// One credential `Secret` exposed to the mover as `envFrom`, optionally under an
/// env-var name `prefix`.
///
/// Almost every mover talks to a single backend and loads its Secret(s) verbatim
/// (`prefix: None`) — kopia reads the plain names (`KOPIA_PASSWORD`, `AWS_*`, …).
/// The replication mover is the exception: it touches two backends in one pod, so
/// the **destination** Secret is delivered under [`kopiur_api::creds::DEST_ENV_PREFIX`]
/// (`envFrom.prefix`) to keep its keys from colliding with the source's identically
/// named ones (issue #200); the mover remaps the prefixed copies onto the plain
/// names only for the `sync-to` subprocess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredsEnvFrom {
    /// Name of the credential `Secret` (must reside in the Job's namespace).
    pub name: String,
    /// Env-var name prefix applied to every key (`envFrom.prefix`); `None` = verbatim.
    pub prefix: Option<String>,
    /// The key in this Secret holding the repository password, when it is not
    /// already `KOPIA_PASSWORD`. `envFrom` cannot rename a key, so the pod also
    /// gets an explicit `KOPIA_PASSWORD` env var read from this key (#725).
    pub password_key: Option<String>,
}

impl CredsEnvFrom {
    /// A Secret loaded verbatim (no prefix) — the single-backend default.
    pub fn plain(name: impl Into<String>) -> Self {
        CredsEnvFrom {
            name: name.into(),
            prefix: None,
            password_key: None,
        }
    }

    /// A Secret whose keys are exposed under `prefix` (the replication destination).
    pub fn prefixed(name: impl Into<String>, prefix: impl Into<String>) -> Self {
        CredsEnvFrom {
            name: name.into(),
            prefix: Some(prefix.into()),
            password_key: None,
        }
    }

    /// Mark this Secret as holding the repository password under `key`, a key
    /// other than `KOPIA_PASSWORD` (pass
    /// [`kopiur_api::creds::RepositoryCredentials::password_key`]). `None` changes nothing.
    pub fn with_password_key(mut self, key: Option<&str>) -> Self {
        self.password_key = key.map(str::to_string);
        self
    }

    /// The explicit `KOPIA_PASSWORD` env var for a password stored under a
    /// custom key: a `valueFrom.secretKeyRef`, so the plaintext never rides the
    /// pod spec. `None` when `envFrom` already delivers it. Carries the same
    /// prefix `envFrom` applies to this Secret's other keys.
    pub fn password_env(&self) -> Option<k8s_openapi::api::core::v1::EnvVar> {
        let key = self.password_key.as_ref()?;
        let name = format!(
            "{}{}",
            self.prefix.as_deref().unwrap_or_default(),
            kopiur_api::creds::KOPIA_PASSWORD_ENV
        );
        Some(secret_key_env(name, &self.name, key))
    }
}

/// The explicit password env vars a pod loading `creds` needs
/// ([`CredsEnvFrom::password_env`]). A container's `env` wins over its
/// `envFrom`, so these also override a stray `KOPIA_PASSWORD` key in a Secret
/// whose configured password key is something else.
pub fn creds_password_env(creds: &[CredsEnvFrom]) -> Vec<k8s_openapi::api::core::v1::EnvVar> {
    creds
        .iter()
        .filter_map(CredsEnvFrom::password_env)
        .collect()
}
