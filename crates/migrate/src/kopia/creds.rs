//! Backend schemes and the credential-key rename plan from the fork's Secret
//! into the derived `-kopiur-creds` Secret.

use std::collections::BTreeMap;

use crate::translate::{Disposition, FieldNote};

/// Which backend a fork `KOPIA_REPOSITORY` URL maps to. Closed enum — the
/// credential planning `match`es it exhaustively. (`gdrive://` is an error,
/// not a variant: kopiur has no Google Drive backend.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KopiaScheme {
    /// `s3://bucket[/prefix]`
    S3,
    /// `gcs://bucket[/path]`
    Gcs,
    /// `azure://container[/path]`
    Azure,
    /// `b2://bucket[/path]`
    B2,
    /// `filesystem:///path`
    Filesystem,
    /// `sftp://[user@]host[:port]/path`
    Sftp,
    /// `webdav://host/path`
    WebDav,
    /// `rclone://remote:/path`
    Rclone,
}

/// One credential-key rename from the fork's Secret into the derived
/// `-kopiur-creds` Secret (the kopiur mover reads kopia's env names, which
/// differ from the fork's for B2/Azure/WebDAV/SFTP).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredRename {
    /// The fork Secret key to read.
    pub from: &'static str,
    /// The kopiur-mover env key to write.
    pub to: &'static str,
}

/// The rename plan per scheme, given the keys actually present in the Secret.
/// Empty means the existing Secret is referenced **in place** (its key names
/// already match the kopiur mover's env contract).
pub fn rename_plan(scheme: KopiaScheme, data: &BTreeMap<String, String>) -> Vec<CredRename> {
    let present = |k: &str| data.contains_key(k);
    match scheme {
        // AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY / AWS_SESSION_TOKEN are
        // exactly what the kopiur mover reads.
        KopiaScheme::S3 => vec![],
        // GCS needs JSON CONTENT under KOPIA_GCS_CREDENTIALS — the fork's
        // GOOGLE_APPLICATION_CREDENTIALS is a file PATH; nothing renames.
        KopiaScheme::Gcs => vec![],
        // The kopiur mover reads AZURE_STORAGE_KEY / AZURE_STORAGE_SAS_TOKEN.
        // When the fork Secret already carries those, reference in place;
        // otherwise rename the legacy AZURE_ACCOUNT_* forms.
        KopiaScheme::Azure => {
            let mut plan = Vec::new();
            if !present("AZURE_STORAGE_KEY") && present("AZURE_ACCOUNT_KEY") {
                plan.push(CredRename {
                    from: "AZURE_ACCOUNT_KEY",
                    to: "AZURE_STORAGE_KEY",
                });
            }
            if !present("AZURE_STORAGE_SAS_TOKEN") && present("AZURE_ACCOUNT_SAS") {
                plan.push(CredRename {
                    from: "AZURE_ACCOUNT_SAS",
                    to: "AZURE_STORAGE_SAS_TOKEN",
                });
            }
            plan
        }
        // kopia's B2 env names differ from the fork's restic-legacy names.
        KopiaScheme::B2 => {
            let mut plan = Vec::new();
            if present("B2_ACCOUNT_ID") {
                plan.push(CredRename {
                    from: "B2_ACCOUNT_ID",
                    to: "B2_KEY_ID",
                });
            }
            if present("B2_APPLICATION_KEY") {
                plan.push(CredRename {
                    from: "B2_APPLICATION_KEY",
                    to: "B2_KEY",
                });
            }
            plan
        }
        KopiaScheme::Filesystem => vec![],
        // The kopiur mover materializes SFTP key/known-hosts from
        // KOPIA_SFTP_KEY_DATA / KOPIA_SFTP_KNOWN_HOSTS (content, not paths).
        KopiaScheme::Sftp => {
            let mut plan = Vec::new();
            if present("SFTP_KNOWN_HOSTS_DATA") {
                plan.push(CredRename {
                    from: "SFTP_KNOWN_HOSTS_DATA",
                    to: "KOPIA_SFTP_KNOWN_HOSTS",
                });
            }
            plan
        }
        KopiaScheme::WebDav => {
            let mut plan = Vec::new();
            if present("WEBDAV_USERNAME") {
                plan.push(CredRename {
                    from: "WEBDAV_USERNAME",
                    to: "KOPIA_WEBDAV_USERNAME",
                });
            }
            if present("WEBDAV_PASSWORD") {
                plan.push(CredRename {
                    from: "WEBDAV_PASSWORD",
                    to: "KOPIA_WEBDAV_PASSWORD",
                });
            }
            plan
        }
        KopiaScheme::Rclone => vec![], // RCLONE_CONFIG handled separately (content sniff)
    }
}

/// Apply a [`rename_plan`] against the Secret data: build the derived Secret's
/// `stringData` and the per-key Mapped notes. Returns `None` when the plan is
/// empty (reference-in-place).
pub(super) fn build_derived(
    plan: &[CredRename],
    derived_name: &str,
    secret_name: &str,
    data: &BTreeMap<String, String>,
    notes: &mut Vec<FieldNote>,
) -> Option<(String, BTreeMap<String, String>)> {
    if plan.is_empty() {
        return None;
    }
    let mut out = BTreeMap::new();
    for rename in plan {
        if let Some(value) = data.get(rename.from) {
            out.insert(rename.to.to_string(), value.clone());
            notes.push(FieldNote {
                field: format!("secret/{secret_name}.{}", rename.from),
                disposition: Disposition::Mapped {
                    to: format!("Secret/{derived_name}.{}", rename.to),
                },
            });
        }
    }
    Some((derived_name.to_string(), out))
}
