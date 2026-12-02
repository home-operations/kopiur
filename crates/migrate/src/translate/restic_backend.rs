//! restic repository adoption: `RESTIC_REPOSITORY` → kopiur backend JSON, and
//! which restic credential keys carry into the kopiur creds Secret.

use super::shared::{prefixify, split_bucket_path};

/// The placeholder a `--resolve-secrets` password Secret carries. A restic
/// password CANNOT initialize a kopia repository's encryption — the user must
/// choose a NEW kopia password; `--apply` refuses to create this value.
pub const PASSWORD_PLACEHOLDER: &str = "REPLACE_ME-choose-a-new-kopia-password";

/// Which backend a `RESTIC_REPOSITORY` URL maps to. Closed enum — the
/// credential carry-over below `match`es it exhaustively.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendScheme {
    /// `s3:…`
    S3,
    /// `b2:bucket[:prefix]`
    B2,
    /// `azure:container[:path]`
    Azure,
    /// `gs:bucket[:path]`
    Gcs,
    /// A local/absolute path.
    Filesystem,
}

/// Parse a `RESTIC_REPOSITORY` URL into a kopiur Backend JSON + its scheme.
/// Supported: `s3:`/`b2:`/`azure:`/`gs:`/local paths; anything else is an
/// error naming the scheme. kopia prefixes are LITERAL strings — the kopiur
/// convention is a trailing slash, normalized here for every scheme.
pub fn backend_from_restic_repository(
    url: &str,
    creds_secret: &str,
) -> Result<(serde_json::Value, BackendScheme), String> {
    if let Some(rest) = url.strip_prefix("s3:") {
        // Forms: s3:https://endpoint/bucket/prefix… or s3:s3.amazonaws.com/bucket/prefix…
        let (endpoint, path) = if let Some(stripped) = rest
            .strip_prefix("https://")
            .or_else(|| rest.strip_prefix("http://"))
        {
            let insecure = rest.starts_with("http://");
            let (host, path) = stripped.split_once('/').ok_or_else(|| {
                format!("RESTIC_REPOSITORY {url:?}: no bucket after the endpoint")
            })?;
            ((host.to_string(), insecure), path)
        } else {
            let (host, path) = rest.split_once('/').ok_or_else(|| {
                format!("RESTIC_REPOSITORY {url:?}: no bucket after the endpoint")
            })?;
            ((host.to_string(), false), path)
        };
        let (bucket, prefix) = split_bucket_path(path);
        let mut s3 = serde_json::json!({
            "bucket": bucket,
            "endpoint": endpoint.0,
            "auth": { "secretRef": { "name": creds_secret } }
        });
        if let Some(p) = prefix {
            s3["prefix"] = serde_json::json!(p);
        }
        if endpoint.1 {
            s3["tls"] = serde_json::json!({ "disableTls": true });
        }
        Ok((serde_json::json!({ "s3": s3 }), BackendScheme::S3))
    } else if let Some(rest) = url.strip_prefix("b2:") {
        let (bucket, prefix) = match rest.split_once(':') {
            Some((b, p)) => (b.to_string(), prefixify(p)),
            None => (rest.to_string(), None),
        };
        let mut b2 = serde_json::json!({
            "bucket": bucket,
            "auth": { "secretRef": { "name": creds_secret } }
        });
        if let Some(p) = prefix {
            b2["prefix"] = serde_json::json!(p);
        }
        Ok((serde_json::json!({ "b2": b2 }), BackendScheme::B2))
    } else if let Some(rest) = url.strip_prefix("azure:") {
        let (container, prefix) = match rest.split_once(':') {
            Some((c, p)) => (c.to_string(), prefixify(p)),
            None => (rest.to_string(), None),
        };
        let mut azure = serde_json::json!({
            "container": container,
            "auth": { "secretRef": { "name": creds_secret } }
        });
        if let Some(p) = prefix {
            azure["prefix"] = serde_json::json!(p);
        }
        Ok((serde_json::json!({ "azure": azure }), BackendScheme::Azure))
    } else if let Some(rest) = url.strip_prefix("gs:") {
        let (bucket, prefix) = match rest.split_once(':') {
            Some((b, p)) => (b.to_string(), prefixify(p)),
            None => (rest.trim_end_matches('/').to_string(), None),
        };
        let mut gcs = serde_json::json!({
            "bucket": bucket,
            "auth": { "secretRef": { "name": creds_secret } }
        });
        if let Some(p) = prefix {
            gcs["prefix"] = serde_json::json!(p);
        }
        Ok((serde_json::json!({ "gcs": gcs }), BackendScheme::Gcs))
    } else if url.starts_with('/') {
        Ok((
            serde_json::json!({ "filesystem": { "path": url } }),
            BackendScheme::Filesystem,
        ))
    } else {
        let scheme = url.split(':').next().unwrap_or(url);
        Err(format!(
            "RESTIC_REPOSITORY {url:?}: scheme {scheme:?} is not translatable (supported: \
             s3/b2/azure/gcs/filesystem); write the kopiur Repository by hand"
        ))
    }
}

/// How one restic credential key carries into the kopiur world.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredCarry {
    /// Copy the VALUE into the kopiur creds Secret under `to` (kopia's env
    /// names differ from restic's for several backends).
    Env {
        /// The restic Secret key to read.
        from: &'static str,
        /// The kopia env key to write.
        to: &'static str,
    },
    /// The VALUE belongs in a backend FIELD, not the Secret.
    BackendField {
        /// The restic Secret key to read.
        from: &'static str,
        /// JSON pointer into the backend object (e.g. `/azure/storageAccount`).
        pointer: &'static str,
    },
}

/// The credential plan per scheme — what kopiur's OWN mover actually reads
/// (`crates/mover/src/credentials.rs` / kopia env contract), which is NOT
/// restic's env surface for B2/Azure/GCS.
pub fn cred_plan(scheme: BackendScheme) -> Vec<CredCarry> {
    match scheme {
        BackendScheme::S3 => vec![
            CredCarry::Env {
                from: "AWS_ACCESS_KEY_ID",
                to: "AWS_ACCESS_KEY_ID",
            },
            CredCarry::Env {
                from: "AWS_SECRET_ACCESS_KEY",
                to: "AWS_SECRET_ACCESS_KEY",
            },
            CredCarry::Env {
                from: "AWS_SESSION_TOKEN",
                to: "AWS_SESSION_TOKEN",
            },
            // kopia takes the region as a backend field, not this env var.
            CredCarry::BackendField {
                from: "AWS_DEFAULT_REGION",
                pointer: "/s3/region",
            },
        ],
        BackendScheme::B2 => vec![
            // restic names vs kopia names differ.
            CredCarry::Env {
                from: "B2_ACCOUNT_ID",
                to: "B2_KEY_ID",
            },
            CredCarry::Env {
                from: "B2_ACCOUNT_KEY",
                to: "B2_KEY",
            },
        ],
        BackendScheme::Azure => vec![
            CredCarry::Env {
                from: "AZURE_ACCOUNT_KEY",
                to: "AZURE_STORAGE_KEY",
            },
            // kopia takes the account NAME as a backend field.
            CredCarry::BackendField {
                from: "AZURE_ACCOUNT_NAME",
                pointer: "/azure/storageAccount",
            },
        ],
        // GCS has no carry: restic's GOOGLE_APPLICATION_CREDENTIALS is a file
        // PATH inside the VolSync pod; kopiur needs the JSON CONTENT under
        // KOPIA_GCS_CREDENTIALS. Surfaced as an Unmappable note by the caller.
        BackendScheme::Gcs => vec![],
        BackendScheme::Filesystem => vec![],
    }
}
