//! The one `valueFrom.secretKeyRef` env-var builder for kopiur pods.

/// An env var sourced from ONE key of a Secret (`valueFrom.secretKeyRef`,
/// `optional: false`), so the plaintext never rides the pod spec and a missing
/// Secret/key fails the pod loudly instead of starting it without the value.
/// The one builder for every password-style env var a kopiur pod carries
/// (`KOPIA_PASSWORD` under a custom key, the replication/seed second-repository
/// passwords, the web-UI server password).
pub fn secret_key_env(
    env_name: impl Into<String>,
    secret: &str,
    key: &str,
) -> k8s_openapi::api::core::v1::EnvVar {
    use k8s_openapi::api::core::v1::{EnvVar, EnvVarSource, SecretKeySelector};
    EnvVar {
        name: env_name.into(),
        value: None,
        value_from: Some(EnvVarSource {
            secret_key_ref: Some(SecretKeySelector {
                name: secret.to_string(),
                key: key.to_string(),
                optional: Some(false),
            }),
            ..Default::default()
        }),
    }
}
