//! Path/remote-addressed schemes: `filesystem://`, `sftp://`, `webdav://`,
//! `rclone://`.

use std::collections::BTreeMap;

use super::super::creds::{KopiaScheme, build_derived, rename_plan};
use super::{SchemeCtx, SchemeOutput, note_mapped};
use crate::translate::{Disposition, FieldNote};

/// `filesystem:///path` — the repository PVC comes from the source's
/// `moverVolumes`.
pub(super) fn filesystem(ctx: &mut SchemeCtx<'_>, rest: &str) -> Result<SchemeOutput, String> {
    let url = ctx.url;
    // filesystem:///path → rest = "/path".
    if !rest.starts_with('/') {
        return Err(format!(
            "KOPIA_REPOSITORY {url:?}: filesystem URLs must carry an absolute path \
             (filesystem:///path)"
        ));
    }
    let mut fs = serde_json::json!({ "path": rest });
    // The fork reaches a filesystem repo through a moverVolumes PVC mounted
    // at /mnt/<mountPath>; kopiur mounts the PVC via backend.filesystem.volume.
    let pvcs: Vec<&str> = ctx
        .mover_volumes
        .map(|vols| {
            vols.iter()
                .filter_map(|v| {
                    v.volume_source
                        .as_ref()?
                        .persistent_volume_claim
                        .as_ref()?
                        .claim_name
                        .as_deref()
                })
                .collect()
        })
        .unwrap_or_default();
    match pvcs.as_slice() {
        [claim] => {
            fs["volume"] = serde_json::json!({ "pvc": { "name": claim } });
            note_mapped(
                &mut ctx.notes,
                "spec.kopia.moverVolumes[pvc]".to_string(),
                format!(
                    "Repository/{}.spec.backend.filesystem.volume.pvc.name \
                     (the PVC backing the repository path)",
                    ctx.repo_name
                ),
            );
        }
        _ => {
            fs["volume"] = serde_json::json!({ "pvc": { "name": "REPLACE_ME-repo-pvc" } });
            ctx.notes.push(FieldNote {
                field: "spec.kopia.moverVolumes".to_string(),
                disposition: Disposition::Unmappable {
                    reason: format!(
                        "expected exactly one repository PVC in moverVolumes (found {}); set \
                         backend.filesystem.volume.pvc.name before applying",
                        pvcs.len()
                    ),
                },
            });
        }
    }
    Ok((
        serde_json::json!({ "filesystem": fs }),
        KopiaScheme::Filesystem,
        None,
    ))
}

/// The parts of an `sftp://[user@]host[:port]/path` URL.
struct SftpUrl<'r> {
    user: Option<&'r str>,
    host: &'r str,
    port: Option<u16>,
    /// `/path`, or empty when the URL has no path.
    path: String,
}

/// Split an `sftp://` URL remainder into its parts. A trailing all-digit
/// `:NNN` is the port (and must fit a TCP port); anything else stays in the
/// host.
fn parse_sftp_url<'r>(url: &str, rest: &'r str) -> Result<SftpUrl<'r>, String> {
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, String::new()),
    };
    let (user, hostport) = match authority.split_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
            let port = p.parse::<u16>().map_err(|_| {
                format!("KOPIA_REPOSITORY {url:?}: SFTP port {p:?} is not a valid TCP port")
            })?;
            (h, Some(port))
        }
        _ => (hostport, None),
    };
    Ok(SftpUrl {
        user,
        host,
        port,
        path,
    })
}

impl SchemeCtx<'_> {
    /// A Secret key's non-empty value (`true` = from the Secret), else the URL
    /// `fallback` (`false`).
    fn pick(&self, key: &str, fallback: Option<&str>) -> Option<(String, bool)> {
        match self.get(key) {
            Some(v) if !v.is_empty() => Some((v.to_string(), true)),
            _ => fallback.map(|f| (f.to_string(), false)),
        }
    }

    /// [`Self::pick`] a REQUIRED SFTP field, recording the Secret key as
    /// Mapped to `sftp.<field>` when it supplied the value.
    fn pick_required_sftp(
        &mut self,
        key: &str,
        fallback: Option<&str>,
        field: &str,
    ) -> Result<String, String> {
        let Some((value, from_secret)) = self.pick(key, fallback.filter(|v| !v.is_empty())) else {
            return Err(format!(
                "KOPIA_REPOSITORY {:?}: no SFTP {field} in URL or {key} key",
                self.url
            ));
        };
        if from_secret {
            let to = format!("Repository/{}.spec.backend.sftp.{field}", self.repo_name);
            self.map_secret_key(key, to);
        }
        Ok(value)
    }
}

/// `sftp://[user@]host[:port]/path` — Secret `SFTP_*` keys override URL parts;
/// auth always points at the derived Secret (key data is content there).
pub(super) fn sftp(ctx: &mut SchemeCtx<'_>, rest: &str) -> Result<SchemeOutput, String> {
    let parsed = parse_sftp_url(ctx.url, rest)?;
    let host = ctx.pick_required_sftp("SFTP_HOST", Some(parsed.host), "host")?;
    let path = ctx.pick_required_sftp("SFTP_PATH", Some(parsed.path.as_str()), "path")?;
    let mut sftp = serde_json::json!({ "host": host, "path": path, "auth": ctx.derived_auth });
    sftp_port_and_user(ctx, &mut sftp, &parsed);
    note_sftp_file_keys(ctx);
    let plan = rename_plan(KopiaScheme::Sftp, ctx.data);
    let derived = build_derived(
        &plan,
        &ctx.derived_name,
        ctx.secret_name,
        ctx.data,
        &mut ctx.notes,
    );
    // SFTP always points auth at the derived Secret (key data is content-
    // based there); emit it even when only KOPIA_SFTP_KEY_DATA remains for
    // the user to fill in. An empty derived Secret is still emitted so the
    // reference resolves.
    let derived = derived.or_else(|| Some((ctx.derived_name.clone(), BTreeMap::new())));
    Ok((
        serde_json::json!({ "sftp": sftp }),
        KopiaScheme::Sftp,
        derived,
    ))
}

/// The optional SFTP `port` / `username`: Secret key first, then the URL.
fn sftp_port_and_user(ctx: &mut SchemeCtx<'_>, sftp: &mut serde_json::Value, url: &SftpUrl<'_>) {
    let repo_name = ctx.repo_name;
    if let Some((port, from_secret)) = ctx
        .pick("SFTP_PORT", None)
        .map(|(v, s)| (v.parse::<u16>().ok(), s))
        .and_then(|(p, s)| p.map(|p| (p, s)))
        .or(url.port.map(|p| (p, false)))
    {
        sftp["port"] = serde_json::json!(port);
        if from_secret {
            ctx.map_secret_key(
                "SFTP_PORT",
                format!("Repository/{repo_name}.spec.backend.sftp.port"),
            );
        }
    }
    if let Some((user, from_secret)) = ctx.pick("SFTP_USERNAME", url.user) {
        sftp["username"] = serde_json::json!(user);
        if from_secret {
            ctx.map_secret_key(
                "SFTP_USERNAME",
                format!("Repository/{repo_name}.spec.backend.sftp.username"),
            );
        }
    }
}

/// The fork's file-path / password SFTP keys have no kopiur equivalent as-is.
fn note_sftp_file_keys(ctx: &mut SchemeCtx<'_>) {
    let derived_name = ctx.derived_name.clone();
    for (key, why) in [
        (
            "SFTP_KEY_FILE",
            format!(
                "a file path in the fork's mover; add the private key content under \
                 {derived_name}.KOPIA_SFTP_KEY_DATA before applying"
            ),
        ),
        (
            "SFTP_KNOWN_HOSTS",
            format!(
                "a file path; put the known_hosts content under \
                 {derived_name}.KOPIA_SFTP_KNOWN_HOSTS instead"
            ),
        ),
        (
            "SFTP_PASSWORD",
            "kopiur's SFTP backend has no password auth; switch to an SSH key and put it \
             under KOPIA_SFTP_KEY_DATA"
                .to_string(),
        ),
    ] {
        if ctx.get(key).is_some() {
            ctx.note_secret_key(key, Disposition::Unmappable { reason: why });
        }
    }
}

/// `webdav://host/path` — `WEBDAV_URL` wins; otherwise `https://` is assumed.
pub(super) fn webdav(ctx: &mut SchemeCtx<'_>, rest: &str) -> Result<SchemeOutput, String> {
    let (url, repo_name) = (ctx.url, ctx.repo_name);
    let (webdav_url, from_secret) = match ctx.get("WEBDAV_URL") {
        Some(u) if !u.is_empty() => (u.to_string(), true),
        _ => (format!("https://{rest}"), false),
    };
    if from_secret {
        ctx.map_secret_key(
            "WEBDAV_URL",
            format!("Repository/{repo_name}.spec.backend.webDav.url"),
        );
    } else {
        note_mapped(
            &mut ctx.notes,
            format!("KOPIA_REPOSITORY ({url})"),
            format!(
                "Repository/{repo_name}.spec.backend.webDav.url (assumed https://; edit if \
                 the server is plain HTTP)"
            ),
        );
    }
    let plan = rename_plan(KopiaScheme::WebDav, ctx.data);
    let auth = ctx.auth_for(plan.is_empty());
    let webdav = serde_json::json!({ "url": webdav_url, "auth": auth });
    let derived = build_derived(
        &plan,
        &ctx.derived_name,
        ctx.secret_name,
        ctx.data,
        &mut ctx.notes,
    );
    Ok((
        serde_json::json!({ "webDav": webdav }),
        KopiaScheme::WebDav,
        derived,
    ))
}

/// `rclone://remote:/path` — an inline `RCLONE_CONFIG` (rclone.conf content)
/// moves into the derived Secret; a path-looking value is unmappable.
pub(super) fn rclone(ctx: &mut SchemeCtx<'_>, rest: &str) -> Result<SchemeOutput, String> {
    let repo_name = ctx.repo_name;
    let derived_name = ctx.derived_name.clone();
    let remote_path = match ctx.get("RCLONE_REMOTE_PATH") {
        Some(p) if !p.is_empty() => {
            ctx.map_secret_key(
                "RCLONE_REMOTE_PATH",
                format!("Repository/{repo_name}.spec.backend.rclone.remotePath"),
            );
            p.to_string()
        }
        _ => rest.to_string(),
    };
    let mut rclone = serde_json::json!({ "remotePath": remote_path });
    let mut derived_map = BTreeMap::new();
    match ctx.get("RCLONE_CONFIG") {
        // An rclone.conf has ini section headers; a path does not.
        Some(cfg) if cfg.contains('[') => {
            derived_map.insert("KOPIA_RCLONE_CONFIG".to_string(), cfg.to_string());
            rclone["configSecretRef"] = serde_json::json!({ "name": derived_name });
            ctx.map_secret_key(
                "RCLONE_CONFIG",
                format!(
                    "Secret/{derived_name}.KOPIA_RCLONE_CONFIG (+ \
                     Repository/{repo_name}.spec.backend.rclone.configSecretRef)"
                ),
            );
        }
        Some(_) => {
            ctx.note_secret_key(
                "RCLONE_CONFIG",
                Disposition::Unmappable {
                    reason: format!(
                        "looks like a file path, not rclone.conf content; put the config \
                         content under {derived_name}.KOPIA_RCLONE_CONFIG and set \
                         backend.rclone.configSecretRef"
                    ),
                },
            );
        }
        None => {}
    }
    if ctx.get("RCLONE_EXE").is_some() {
        ctx.note_secret_key(
            "RCLONE_EXE",
            Disposition::Ignored {
                reason: "the kopiur mover image ships its own rclone binary".to_string(),
            },
        );
    }
    let derived = (!derived_map.is_empty()).then_some((derived_name, derived_map));
    Ok((
        serde_json::json!({ "rclone": rclone }),
        KopiaScheme::Rclone,
        derived,
    ))
}
