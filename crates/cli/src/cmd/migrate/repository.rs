//! Deriving kopiur `Repository` (+ credential `Secret`) objects from a VolSync
//! repository Secret under `--resolve-secrets`: restic (new, empty repository)
//! and fork kopia (adopted in place).

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::Secret;

// The pure translation core lives in the `kopiur-migrate` crate; the bare
// `kopia::`/`translate::`/`volsync_types::` paths in this file resolve
// through these imports.
use kopiur_migrate::{kopia, translate, volsync_types};

use super::{MoverKind, RepoKey};
use crate::error::CliError;
use translate::{FieldNote, PASSWORD_PLACEHOLDER};

/// Build the Repository + Secrets from a restic repository Secret
/// (`--resolve-secrets`). Returns `(repository_ref, objects, notes)`: the
/// `repositoryRef` value, the Repository + Secret objects, and the per-field
/// accounting notes.
pub(super) fn emit_repository_objects(
    namespace: &str,
    restic_secret_name: &str,
    restic_secret: &Secret,
) -> Result<(serde_json::Value, Vec<serde_json::Value>, Vec<FieldNote>), CliError> {
    let data = restic_secret.data.clone().unwrap_or_default();
    let get = |key: &str| -> Option<String> {
        data.get(key)
            .and_then(|v| String::from_utf8(v.0.clone()).ok())
    };
    let url = get("RESTIC_REPOSITORY").ok_or_else(|| CliError::MigrationInput {
        what: format!(
            "restic Secret {namespace}/{restic_secret_name} has no RESTIC_REPOSITORY key"
        ),
        fix: "point --repository at an existing kopiur Repository instead, or fix the Secret"
            .into(),
    })?;

    let creds_name = format!("{restic_secret_name}-kopiur-creds");
    let password_name = format!("{restic_secret_name}-kopiur-password");
    let repo_name = format!("{restic_secret_name}-kopiur");

    let (mut backend, scheme) = translate::backend_from_restic_repository(&url, &creds_name)
        .map_err(|reason| CliError::MigrationInput {
            what: reason,
            fix: "author the kopiur Repository by hand and pass it via --repository".into(),
        })?;

    let mut notes = vec![FieldNote {
        field: format!("secret/{restic_secret_name}.RESTIC_REPOSITORY"),
        disposition: translate::Disposition::Mapped {
            to: format!("Repository/{repo_name}.spec.backend"),
        },
    }];

    let mut objects = Vec::new();
    // Carry credentials the way kopiur's MOVER reads them (kopia's env names
    // and backend fields — not restic's names; see translate::cred_plan).
    let mut creds_data = BTreeMap::new();
    for carry in translate::cred_plan(scheme) {
        match carry {
            translate::CredCarry::Env { from, to } => {
                if let Some(value) = get(from) {
                    creds_data.insert(to.to_string(), value);
                    notes.push(FieldNote {
                        field: format!("secret/{restic_secret_name}.{from}"),
                        disposition: translate::Disposition::Mapped {
                            to: format!("Secret/{creds_name}.{to}"),
                        },
                    });
                }
            }
            translate::CredCarry::BackendField { from, pointer } => {
                if let Some(value) = get(from) {
                    if let Some(slot) = backend.pointer_mut(pointer) {
                        *slot = serde_json::json!(value);
                    } else {
                        // Parent object exists (the scheme just built it);
                        // insert the leaf key.
                        let (parent, key) = pointer.rsplit_once('/').expect("pointer has a key");
                        if let Some(obj) =
                            backend.pointer_mut(parent).and_then(|v| v.as_object_mut())
                        {
                            obj.insert(key.to_string(), serde_json::json!(value));
                        }
                    }
                    notes.push(FieldNote {
                        field: format!("secret/{restic_secret_name}.{from}"),
                        disposition: translate::Disposition::Mapped {
                            to: format!("Repository/{repo_name}.spec.backend{pointer}"),
                        },
                    });
                }
            }
        }
    }
    if matches!(scheme, translate::BackendScheme::Gcs) {
        notes.push(FieldNote {
            field: format!("secret/{restic_secret_name}.GOOGLE_APPLICATION_CREDENTIALS"),
            disposition: translate::Disposition::Unmappable {
                reason: format!(
                    "restic stores a file path, but kopiur needs the service-account JSON \
                     itself in {creds_name}.KOPIA_GCS_CREDENTIALS; add it before applying"
                ),
            },
        });
    }
    if !creds_data.is_empty() {
        objects.push(serde_json::json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": { "name": creds_name, "namespace": namespace },
            "stringData": creds_data,
        }));
    }
    // The kopia password CANNOT be the restic password's hash-of-use — and
    // reusing the same passphrase across tools is its own hazard. Emit an
    // explicitly-invalid placeholder; --apply refuses it.
    notes.push(FieldNote {
        field: format!("secret/{restic_secret_name}.RESTIC_PASSWORD"),
        disposition: translate::Disposition::Unmappable {
            reason: format!(
                "kopia needs a new password; set the REPLACE_ME placeholder in \
                 {password_name} before applying"
            ),
        },
    });
    objects.push(serde_json::json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": { "name": password_name, "namespace": namespace },
        "stringData": { "KOPIA_PASSWORD": PASSWORD_PLACEHOLDER },
    }));
    objects.push(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Repository",
        "metadata": { "name": repo_name, "namespace": namespace },
        "spec": {
            "backend": backend,
            "encryption": { "passwordSecretRef": { "name": password_name, "key": "KOPIA_PASSWORD" } },
            "create": { "enabled": true }
        }
    }));
    let repo_ref = serde_json::json!({ "kind": "Repository", "name": repo_name });
    Ok((repo_ref, objects, notes))
}

/// Build the Repository (+ optional derived rename-Secret) that ADOPTS a fork
/// kopia repository in place. The existing VolSync Secret is referenced — its
/// `KOPIA_PASSWORD` becomes `encryption.passwordSecretRef` and (where kopia's
/// env names already match) its backend keys serve as `auth.secretRef` — and
/// NO `create` block is emitted: the repository must already exist, so a
/// mis-parsed backend can never silently initialize a fresh empty repo.
/// Returns `(repository_ref, objects, notes)`.
pub(super) fn emit_kopia_repository_objects(
    namespace: &str,
    secret_name: &str,
    secret: &Secret,
    mover_volumes: Option<&[volsync_types::MoverVolume]>,
) -> Result<(serde_json::Value, Vec<serde_json::Value>, Vec<FieldNote>), CliError> {
    let data: BTreeMap<String, String> = secret
        .data
        .clone()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(k, v)| String::from_utf8(v.0).ok().map(|v| (k, v)))
        .collect();
    let url = data
        .get("KOPIA_REPOSITORY")
        .ok_or_else(|| CliError::MigrationInput {
            what: format!("kopia Secret {namespace}/{secret_name} has no KOPIA_REPOSITORY key"),
            fix: "point --repository at an existing kopiur Repository instead, or fix the Secret"
                .into(),
        })?;
    if !data.contains_key("KOPIA_PASSWORD") {
        return Err(CliError::MigrationInput {
            what: format!("kopia Secret {namespace}/{secret_name} has no KOPIA_PASSWORD key"),
            fix: "fix the Secret, or pass --repository to skip secret resolution".into(),
        });
    }

    let repo_name = format!("{secret_name}-kopiur");
    let plan = kopia::backend_from_kopia_repository(&kopia::KopiaBackendInput {
        url,
        secret_name,
        repo_name: &repo_name,
        data: &data,
        mover_volumes,
    })
    .map_err(|reason| CliError::MigrationInput {
        what: reason,
        fix: "author the kopiur Repository by hand and pass it via --repository".into(),
    })?;

    let mut notes = vec![
        FieldNote {
            field: format!("secret/{secret_name}.KOPIA_REPOSITORY"),
            disposition: translate::Disposition::Mapped {
                to: format!(
                    "Repository/{repo_name}.spec.backend (existing repository reused; no \
                     create block)"
                ),
            },
        },
        FieldNote {
            field: format!("secret/{secret_name}.KOPIA_PASSWORD"),
            disposition: translate::Disposition::Mapped {
                to: format!(
                    "Repository/{repo_name}.spec.encryption.passwordSecretRef (referenced in \
                     place; keep Secret {secret_name:?} when removing VolSync)"
                ),
            },
        },
    ];
    notes.extend(plan.notes);

    let mut objects = Vec::new();
    if let Some((derived_name, string_data)) = plan.derived_creds {
        objects.push(serde_json::json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": { "name": derived_name, "namespace": namespace },
            "stringData": string_data,
        }));
    }
    objects.push(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Repository",
        "metadata": { "name": repo_name, "namespace": namespace },
        "spec": {
            "backend": plan.backend,
            "encryption": {
                "passwordSecretRef": { "name": secret_name, "key": "KOPIA_PASSWORD" }
            }
        }
    }));
    let repo_ref = serde_json::json!({ "kind": "Repository", "name": repo_name });
    Ok((repo_ref, objects, notes))
}

/// Refuse a Secret referenced by BOTH movers under `--resolve-secrets`: their
/// derived Repositories would share the `<secret>-kopiur` name, and the second
/// server-side apply would silently overwrite the first.
pub(super) fn check_cross_mover_collision(
    emitted_repos: &BTreeMap<RepoKey, serde_json::Value>,
    mover_kind: MoverKind,
    namespace: &str,
    secret_name: &str,
) -> Result<(), CliError> {
    let other_mover = match mover_kind {
        MoverKind::Restic => MoverKind::Kopia,
        MoverKind::Kopia => MoverKind::Restic,
    };
    if emitted_repos.contains_key(&(other_mover, namespace.to_string(), secret_name.to_string())) {
        return Err(CliError::MigrationInput {
            what: format!(
                "Secret {secret_name:?} is used by both a restic and a kopia VolSync object, \
                 so both derived Repositories would be named {secret_name}-kopiur"
            ),
            fix: "migrate the two movers in separate runs using --name, or pass --repository"
                .into(),
        });
    }
    Ok(())
}
