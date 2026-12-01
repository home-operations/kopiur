//! Pure fork-kopia → kopiur translation (`perfectra1n/volsync`'s kopia mover).
//!
//! Unlike restic, the fork's repository **IS a kopia repository**: translation
//! adopts it in place — same backend, same `KOPIA_PASSWORD` (referenced from
//! the existing Secret, never copied), and every existing snapshot preserved.
//! The one property that makes adoption seamless is **identity continuity**:
//! the fork records snapshots as `<sanitized-name>@<sanitized-namespace>:/data`
//! (or explicit overrides), so every translated `SnapshotPolicy` pins
//! `spec.identity` + `sources[0].sourcePathOverride` to exactly that identity.
//! Omitting the pin would silently fork the snapshot history.
//!
//! Same accounting contract as [`super::translate`]: every fork field the
//! translator reads lands in an explicit [`Disposition`] — nothing is silently
//! dropped.

use std::collections::BTreeMap;

use super::translate::{Disposition, FieldNote, Translation};
use super::volsync_types::{MoverVolume, ReplicationDestinationSpec, ReplicationSourceSpec};

/// The fork's fallback identity when sanitization leaves nothing
/// (`builder.go` `defaultUsername`).
pub const FORK_DEFAULT_IDENTITY: &str = "volsync-default";

/// The fork's username length cap (`builder.go` `maxUsernameLength`).
const FORK_MAX_USERNAME_LEN: usize = 50;

/// The path the fork's mover snapshots when no `sourcePathOverride` is set
/// (its PVC mount point).
pub const FORK_DEFAULT_SOURCE_PATH: &str = "/data";

/// Port of the fork's `internal/controller/mover/kopia/builder.go::sanitizeForIdentifier`.
/// Keeps `[a-zA-Z0-9-]`; `_` is kept when `allow_underscore` else mapped to `-`;
/// `.` is kept only when `allow_dots` (otherwise DROPPED); everything else is
/// dropped. Then trims leading/trailing `-` (+`_` when allowed, +`.` when
/// allowed). **Bug-for-bug parity is required**: the emitted identity must equal
/// what the fork wrote into the kopia repository, or snapshot history forks.
fn sanitize_for_identifier(input: &str, allow_underscore: bool, allow_dots: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' => out.push(c),
            '_' if allow_underscore => out.push(c),
            '_' => out.push('-'),
            '.' if allow_dots => out.push(c),
            _ => {}
        }
    }
    let trim: &[char] = match (allow_underscore, allow_dots) {
        (true, true) => &['-', '_', '.'],
        (true, false) => &['-', '_'],
        (false, true) => &['-', '.'],
        (false, false) => &['-'],
    };
    out.trim_matches(trim).to_string()
}

/// The fork's default kopia **username** for a ReplicationSource: its
/// `metadata.name` through `sanitizeForIdentifier(name, true, false)` (keeps
/// `_`, drops `.`), trimmed, then truncated to 50 bytes — truncation happens
/// AFTER trimming, with **no re-trim**, so a truncated result may end in `-`/`_`
/// (parity with `builder.go::generateUsername`). Empty → `volsync-default`.
pub fn sanitize_username(object_name: &str) -> String {
    let valid = sanitize_for_identifier(object_name, true, false);
    if valid.is_empty() {
        return FORK_DEFAULT_IDENTITY.to_string();
    }
    if valid.len() > FORK_MAX_USERNAME_LEN {
        return valid[..FORK_MAX_USERNAME_LEN].to_string();
    }
    valid
}

/// The fork's default kopia **hostname**: the namespace through
/// `sanitizeForIdentifier(ns, false, true)` (`_`→`-`, dots KEPT), with NO length
/// cap; empty falls back to the sanitized object name, then `volsync-default`
/// (parity with `builder.go::generateHostname`/`sanitizeForHostname`).
pub fn sanitize_hostname(namespace: &str, fallback_name: &str) -> String {
    let ns = sanitize_for_identifier(namespace, false, true);
    if !ns.is_empty() {
        return ns;
    }
    let name = sanitize_for_identifier(fallback_name, false, true);
    if !name.is_empty() {
        return name;
    }
    FORK_DEFAULT_IDENTITY.to_string()
}

/// Resolve the kopia identity the fork recorded for a ReplicationSource:
/// explicit overrides are used **verbatim** (the fork applies no sanitization
/// to them); defaults are the sanitized name/namespace.
pub fn fork_identity(
    rs_name: &str,
    namespace: &str,
    username_override: Option<&str>,
    hostname_override: Option<&str>,
) -> (String, String) {
    let username = match username_override {
        Some(u) if !u.is_empty() => u.to_string(),
        _ => sanitize_username(rs_name),
    };
    let hostname = match hostname_override {
        Some(h) if !h.is_empty() => h.to_string(),
        _ => sanitize_hostname(namespace, rs_name),
    };
    (username, hostname)
}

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

/// The backend translated from a fork repository Secret.
#[derive(Debug)]
pub struct KopiaBackendPlan {
    /// The kopiur `spec.backend` JSON (externally-tagged).
    pub backend: serde_json::Value,
    /// Which scheme the URL selected.
    pub scheme: KopiaScheme,
    /// A derived rename-Secret to emit (`name`, `stringData`), only when key
    /// names had to change; `None` means the fork Secret serves as-is.
    pub derived_creds: Option<(String, BTreeMap<String, String>)>,
    /// Per-key accounting for the Secret's backend keys.
    pub notes: Vec<FieldNote>,
}

/// Inputs to [`backend_from_kopia_repository`], grouped for readability.
#[derive(Debug)]
pub struct KopiaBackendInput<'a> {
    /// The Secret's `KOPIA_REPOSITORY` value.
    pub url: &'a str,
    /// The fork Secret's name (referenced in place where possible).
    pub secret_name: &'a str,
    /// The kopiur Repository name being emitted (for accounting lines).
    pub repo_name: &'a str,
    /// The decoded Secret data.
    pub data: &'a BTreeMap<String, String>,
    /// The source's `moverVolumes` (a PVC here is how the fork reaches a
    /// `filesystem://` repository).
    pub mover_volumes: Option<&'a [MoverVolume]>,
}

/// Push a `Mapped` accounting note (free fn, not a closure, so call sites can
/// also push to `notes` directly without fighting the borrow checker).
fn note_mapped(notes: &mut Vec<FieldNote>, field: String, to: String) {
    notes.push(FieldNote {
        field,
        disposition: Disposition::Mapped { to },
    });
}

/// The fork ignores the URL's path portion for gcs/azure/b2 — record that
/// loudly so a user who *believed* the path mattered learns the repository
/// actually lives at the bucket/container root.
fn note_ignored_url_path(notes: &mut Vec<FieldNote>, url: &str, path: &str, backend: &str) {
    notes.push(FieldNote {
        field: format!("KOPIA_REPOSITORY ({url})"),
        disposition: Disposition::Ignored {
            reason: format!(
                "the fork passes no --prefix for {backend}, so the URL path {path:?} was always \
                 ignored; the repository is adopted at the root"
            ),
        },
    });
}

/// "true"/"1"/"yes", case-insensitive — how the fork's entry.sh reads its
/// boolean-ish env values.
/// The fork mover's cache knobs, as read off a ReplicationSource/Destination.
struct ForkCache<'a> {
    capacity: Option<&'a str>,
    storage_class: Option<&'a str>,
    metadata_mb: Option<i64>,
    content_mb: Option<i64>,
}

/// Translate the fork's mover cache knobs into a kopiur `mover.cache` block for
/// `kind` (`SnapshotPolicy` / `Restore`), recording every field.
///
/// The MiB budgets carry over as `metadataCacheSizeMb` / `contentCacheSizeMb` —
/// unless, against `cacheCapacity`, they would fail kopiur's admission bound (each
/// within the capacity, the pair within 90% of it; #613). VolSync accepted such
/// budgets and the cache then filled its volume; emitting them would only produce a
/// manifest the webhook refuses. They are dropped instead — marked `Unmappable`
/// (so `--strict` flags it) — and kopiur's capacity defaults apply.
fn map_mover_cache(
    t: &mut Translation,
    kind: &str,
    fork: ForkCache<'_>,
) -> serde_json::Map<String, serde_json::Value> {
    let mut cache = serde_json::Map::new();
    if let Some(cap) = fork.capacity {
        cache.insert("capacity".into(), serde_json::json!(cap));
        t.mapped(
            "spec.kopia.cacheCapacity",
            &format!("{kind}.spec.mover.cache.capacity"),
        );
    }
    if let Some(class) = fork.storage_class {
        cache.insert("storageClassName".into(), serde_json::json!(class));
        t.mapped(
            "spec.kopia.cacheStorageClassName",
            &format!("{kind}.spec.mover.cache.storageClassName"),
        );
    }
    let candidate = kopiur_api::common::CacheDefaults {
        capacity: fork.capacity.map(str::to_string),
        metadata_cache_size_mb: fork.metadata_mb,
        content_cache_size_mb: fork.content_mb,
        ..Default::default()
    };
    if let Some(err) = kopiur_api::validate::validate_cache_legacy_budgets(
        Some(&candidate),
        None,
        &format!("{kind}.spec.mover.cache"),
    ) {
        for field in [
            fork.metadata_mb
                .map(|_| "spec.kopia.metadataCacheSizeLimitMB"),
            fork.content_mb
                .map(|_| "spec.kopia.contentCacheSizeLimitMB"),
        ]
        .into_iter()
        .flatten()
        {
            t.unmappable(
                field,
                &format!(
                    "the fork's cache budgets do not fit cacheCapacity ({err}). kopiur refuses \
                     them, because kopia overshoots its cache budgets between sweeps and the \
                     cache then fills its volume. Dropped: kopiur defaults the budgets to 60% \
                     (content) and 15% (metadata) of the capacity. Set \
                     mover.cache.contentCacheSize/metadataCacheSize by hand to override."
                ),
            );
        }
        return cache;
    }
    if let Some(mb) = fork.metadata_mb {
        cache.insert("metadataCacheSizeMb".into(), serde_json::json!(mb));
        t.mapped(
            "spec.kopia.metadataCacheSizeLimitMB",
            &format!("{kind}.spec.mover.cache.metadataCacheSizeMb"),
        );
    }
    if let Some(mb) = fork.content_mb {
        cache.insert("contentCacheSizeMb".into(), serde_json::json!(mb));
        t.mapped(
            "spec.kopia.contentCacheSizeLimitMB",
            &format!("{kind}.spec.mover.cache.contentCacheSizeMb"),
        );
    }
    cache
}

fn truthy(v: &str) -> bool {
    matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes")
}

/// kopia prefixes are literal strings; a missing trailing slash concatenates
/// the prefix with object names. The fork's `entry.sh` appends one for S3
/// ("Added trailing slash to S3 prefix for proper directory separation") —
/// this MUST match it, or adoption points at the wrong blobs.
fn prefixify(p: &str) -> Option<String> {
    let trimmed = p.trim_matches('/');
    (!trimmed.is_empty()).then(|| format!("{trimmed}/"))
}

/// Split `bucket[/path…]` into (bucket, prefix). Only S3 USES the prefix —
/// see [`split_bucket_only`] for the backends whose URL path the fork ignores.
fn split_bucket_path(rest: &str) -> (String, Option<String>) {
    match rest.split_once('/') {
        Some((b, p)) => (b.to_string(), prefixify(p)),
        None => (rest.trim_end_matches('/').to_string(), None),
    }
}

/// gcs/azure/b2 bucket extraction. PARITY: the fork's `entry.sh` passes NO
/// `--prefix` for these backends — the URL's path portion is silently IGNORED
/// and the repository lives at the bucket/container ROOT. Carrying the path
/// into a kopiur prefix would adopt a location the fork never wrote to, so it
/// is dropped here with an explicit accounting note from the caller.
fn split_bucket_only(rest: &str) -> (String, Option<String>) {
    match rest.split_once('/') {
        Some((b, p)) => {
            let ignored = p.trim_matches('/');
            (
                b.to_string(),
                (!ignored.is_empty()).then(|| ignored.to_string()),
            )
        }
        None => (rest.trim_end_matches('/').to_string(), None),
    }
}

/// Parse a fork `KOPIA_REPOSITORY` URL (+ the Secret's backend env keys) into a
/// kopiur Backend plan. The fork's URL forms are kopia-native (`s3://bucket`),
/// NOT restic's (`s3:endpoint/bucket`) — see the fork's `mover-kopia/entry.sh`.
/// Secret keys can override URL parts (notably `KOPIA_S3_BUCKET` beats the URL
/// bucket); each consumed key gets an accounting note.
#[allow(clippy::too_many_lines)] // one arm per scheme; splitting hides the symmetry
pub fn backend_from_kopia_repository(
    input: &KopiaBackendInput<'_>,
) -> Result<KopiaBackendPlan, String> {
    let KopiaBackendInput {
        url,
        secret_name,
        repo_name,
        data,
        mover_volumes,
    } = input;
    let get = |key: &str| data.get(key).map(String::as_str);
    let mut notes: Vec<FieldNote> = Vec::new();
    let derived_name = format!("{secret_name}-kopiur-creds");
    let in_place_auth = serde_json::json!({ "secretRef": { "name": secret_name } });
    let derived_auth = serde_json::json!({ "secretRef": { "name": derived_name } });

    let (backend, scheme, mut derived) = if let Some(rest) = url.strip_prefix("s3://") {
        let (url_bucket, prefix) = split_bucket_path(rest);
        // KOPIA_S3_BUCKET beats the URL bucket (fork entry.sh precedence).
        let bucket = match get("KOPIA_S3_BUCKET") {
            Some(b) if !b.is_empty() => {
                note_mapped(
                    &mut notes,
                    format!("secret/{secret_name}.KOPIA_S3_BUCKET"),
                    format!(
                        "Repository/{repo_name}.spec.backend.s3.bucket (overrides URL bucket \
                         {url_bucket:?}, as the fork does)"
                    ),
                );
                b.to_string()
            }
            _ => url_bucket,
        };
        if bucket.is_empty() {
            return Err(format!(
                "KOPIA_REPOSITORY {url:?}: no bucket in the URL or KOPIA_S3_BUCKET key"
            ));
        }
        let mut s3 = serde_json::json!({ "bucket": bucket, "auth": in_place_auth });
        if let Some(p) = prefix {
            s3["prefix"] = serde_json::json!(p);
        }
        let mut disable_tls = false;
        let endpoint_key = ["KOPIA_S3_ENDPOINT", "AWS_S3_ENDPOINT"]
            .into_iter()
            .find(|k| get(k).is_some_and(|v| !v.is_empty()));
        if let Some(key) = endpoint_key {
            let raw = get(key).expect("checked");
            let host = if let Some(h) = raw.strip_prefix("http://") {
                disable_tls = true;
                h
            } else {
                raw.strip_prefix("https://").unwrap_or(raw)
            };
            s3["endpoint"] = serde_json::json!(host.trim_end_matches('/'));
            note_mapped(
                &mut notes,
                format!("secret/{secret_name}.{key}"),
                format!("Repository/{repo_name}.spec.backend.s3.endpoint"),
            );
        }
        for key in ["KOPIA_S3_DISABLE_TLS", "AWS_S3_DISABLE_TLS"] {
            if get(key).is_some_and(truthy) {
                disable_tls = true;
                note_mapped(
                    &mut notes,
                    format!("secret/{secret_name}.{key}"),
                    format!("Repository/{repo_name}.spec.backend.s3.tls.disableTls"),
                );
            }
        }
        if disable_tls {
            s3["tls"] = serde_json::json!({ "disableTls": true });
        }
        if let Some(key) = ["AWS_REGION", "AWS_DEFAULT_REGION"]
            .into_iter()
            .find(|k| get(k).is_some_and(|v| !v.is_empty()))
        {
            s3["region"] = serde_json::json!(get(key).expect("checked"));
            note_mapped(
                &mut notes,
                format!("secret/{secret_name}.{key}"),
                format!("Repository/{repo_name}.spec.backend.s3.region"),
            );
        }
        for key in [
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
        ] {
            if get(key).is_some() {
                note_mapped(
                    &mut notes,
                    format!("secret/{secret_name}.{key}"),
                    format!(
                        "referenced in place by Repository/{repo_name}.spec.backend.s3.auth.secretRef"
                    ),
                );
            }
        }
        (serde_json::json!({ "s3": s3 }), KopiaScheme::S3, None)
    } else if let Some(rest) = url.strip_prefix("gcs://") {
        let (url_bucket, ignored_path) = split_bucket_only(rest);
        let bucket = match ["KOPIA_GCS_BUCKET", "GCS_BUCKET"]
            .into_iter()
            .find(|k| get(k).is_some_and(|v| !v.is_empty()))
        {
            Some(key) => {
                note_mapped(
                    &mut notes,
                    format!("secret/{secret_name}.{key}"),
                    format!(
                        "Repository/{repo_name}.spec.backend.gcs.bucket (overrides URL bucket)"
                    ),
                );
                get(key).expect("checked").to_string()
            }
            None => url_bucket,
        };
        if bucket.is_empty() {
            return Err(format!(
                "KOPIA_REPOSITORY {url:?}: no bucket in the URL or KOPIA_GCS_BUCKET key"
            ));
        }
        if let Some(path) = ignored_path {
            note_ignored_url_path(&mut notes, url, &path, "gcs");
        }
        let gcs = serde_json::json!({ "bucket": bucket, "auth": derived_auth });
        notes.push(FieldNote {
            field: format!("secret/{secret_name}.GOOGLE_APPLICATION_CREDENTIALS"),
            disposition: Disposition::Unmappable {
                reason: format!(
                    "the fork stores a file path here; kopiur needs the service-account JSON \
                     content. Add it under {derived_name}.KOPIA_GCS_CREDENTIALS before applying"
                ),
            },
        });
        (serde_json::json!({ "gcs": gcs }), KopiaScheme::Gcs, None)
    } else if let Some(rest) = url.strip_prefix("azure://") {
        let (url_container, ignored_path) = split_bucket_only(rest);
        let container = match get("KOPIA_AZURE_CONTAINER") {
            Some(c) if !c.is_empty() => {
                note_mapped(
                    &mut notes,
                    format!("secret/{secret_name}.KOPIA_AZURE_CONTAINER"),
                    format!(
                        "Repository/{repo_name}.spec.backend.azure.container (overrides URL \
                         container)"
                    ),
                );
                c.to_string()
            }
            _ => url_container,
        };
        if container.is_empty() {
            return Err(format!(
                "KOPIA_REPOSITORY {url:?}: no container in the URL or KOPIA_AZURE_CONTAINER key"
            ));
        }
        if let Some(path) = ignored_path {
            note_ignored_url_path(&mut notes, url, &path, "azure");
        }
        let plan = rename_plan(KopiaScheme::Azure, data);
        let auth = if plan.is_empty() {
            for key in ["AZURE_STORAGE_KEY", "AZURE_STORAGE_SAS_TOKEN"] {
                if get(key).is_some() {
                    note_mapped(
                        &mut notes,
                        format!("secret/{secret_name}.{key}"),
                        format!(
                            "referenced in place by \
                             Repository/{repo_name}.spec.backend.azure.auth.secretRef"
                        ),
                    );
                }
            }
            in_place_auth.clone()
        } else {
            derived_auth.clone()
        };
        let mut azure = serde_json::json!({ "container": container, "auth": auth });
        if let Some(key) = ["AZURE_ACCOUNT_NAME", "AZURE_STORAGE_ACCOUNT"]
            .into_iter()
            .find(|k| get(k).is_some_and(|v| !v.is_empty()))
        {
            // kopia takes the account NAME as a backend field, not env.
            azure["storageAccount"] = serde_json::json!(get(key).expect("checked"));
            note_mapped(
                &mut notes,
                format!("secret/{secret_name}.{key}"),
                format!("Repository/{repo_name}.spec.backend.azure.storageAccount"),
            );
        }
        let derived = build_derived(&plan, &derived_name, secret_name, data, &mut notes);
        (
            serde_json::json!({ "azure": azure }),
            KopiaScheme::Azure,
            derived,
        )
    } else if let Some(rest) = url.strip_prefix("b2://") {
        let (url_bucket, ignored_path) = split_bucket_only(rest);
        let bucket = match get("KOPIA_B2_BUCKET") {
            Some(b) if !b.is_empty() => {
                note_mapped(
                    &mut notes,
                    format!("secret/{secret_name}.KOPIA_B2_BUCKET"),
                    format!("Repository/{repo_name}.spec.backend.b2.bucket (overrides URL bucket)"),
                );
                b.to_string()
            }
            _ => url_bucket,
        };
        if bucket.is_empty() {
            return Err(format!(
                "KOPIA_REPOSITORY {url:?}: no bucket in the URL or KOPIA_B2_BUCKET key"
            ));
        }
        if let Some(path) = ignored_path {
            note_ignored_url_path(&mut notes, url, &path, "b2");
        }
        let plan = rename_plan(KopiaScheme::B2, data);
        let auth = if plan.is_empty() {
            in_place_auth.clone()
        } else {
            derived_auth.clone()
        };
        let b2 = serde_json::json!({ "bucket": bucket, "auth": auth });
        let derived = build_derived(&plan, &derived_name, secret_name, data, &mut notes);
        (serde_json::json!({ "b2": b2 }), KopiaScheme::B2, derived)
    } else if let Some(rest) = url.strip_prefix("filesystem://") {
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
        let pvcs: Vec<&str> = mover_volumes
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
                    &mut notes,
                    "spec.kopia.moverVolumes[pvc]".to_string(),
                    format!(
                        "Repository/{repo_name}.spec.backend.filesystem.volume.pvc.name \
                         (the PVC backing the repository path)"
                    ),
                );
            }
            _ => {
                fs["volume"] = serde_json::json!({ "pvc": { "name": "REPLACE_ME-repo-pvc" } });
                notes.push(FieldNote {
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
        (
            serde_json::json!({ "filesystem": fs }),
            KopiaScheme::Filesystem,
            None,
        )
    } else if let Some(rest) = url.strip_prefix("sftp://") {
        // sftp://[user@]host[:port]/path — Secret SFTP_* keys override URL parts.
        let (authority, url_path) = match rest.split_once('/') {
            Some((a, p)) => (a, format!("/{p}")),
            None => (rest, String::new()),
        };
        let (url_user, hostport) = match authority.split_once('@') {
            Some((u, h)) => (Some(u), h),
            None => (None, authority),
        };
        let (url_host, url_port) = match hostport.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
                let port = p.parse::<u16>().map_err(|_| {
                    format!("KOPIA_REPOSITORY {url:?}: SFTP port {p:?} is not a valid TCP port")
                })?;
                (h, Some(port))
            }
            _ => (hostport, None),
        };
        let pick = |key: &str, fallback: Option<&str>| -> Option<(String, bool)> {
            match get(key) {
                Some(v) if !v.is_empty() => Some((v.to_string(), true)),
                _ => fallback.map(|f| (f.to_string(), false)),
            }
        };
        let Some((host, host_from_secret)) =
            pick("SFTP_HOST", Some(url_host).filter(|h| !h.is_empty()))
        else {
            return Err(format!(
                "KOPIA_REPOSITORY {url:?}: no SFTP host in URL or SFTP_HOST key"
            ));
        };
        if host_from_secret {
            note_mapped(
                &mut notes,
                format!("secret/{secret_name}.SFTP_HOST"),
                format!("Repository/{repo_name}.spec.backend.sftp.host"),
            );
        }
        let Some((path, path_from_secret)) = pick(
            "SFTP_PATH",
            Some(url_path.as_str()).filter(|p| !p.is_empty()),
        ) else {
            return Err(format!(
                "KOPIA_REPOSITORY {url:?}: no SFTP path in URL or SFTP_PATH key"
            ));
        };
        if path_from_secret {
            note_mapped(
                &mut notes,
                format!("secret/{secret_name}.SFTP_PATH"),
                format!("Repository/{repo_name}.spec.backend.sftp.path"),
            );
        }
        let mut sftp = serde_json::json!({ "host": host, "path": path, "auth": derived_auth });
        if let Some((port, from_secret)) = pick("SFTP_PORT", None)
            .map(|(v, s)| (v.parse::<u16>().ok(), s))
            .and_then(|(p, s)| p.map(|p| (p, s)))
            .or(url_port.map(|p| (p, false)))
        {
            sftp["port"] = serde_json::json!(port);
            if from_secret {
                note_mapped(
                    &mut notes,
                    format!("secret/{secret_name}.SFTP_PORT"),
                    format!("Repository/{repo_name}.spec.backend.sftp.port"),
                );
            }
        }
        if let Some((user, from_secret)) = pick("SFTP_USERNAME", url_user) {
            sftp["username"] = serde_json::json!(user);
            if from_secret {
                note_mapped(
                    &mut notes,
                    format!("secret/{secret_name}.SFTP_USERNAME"),
                    format!("Repository/{repo_name}.spec.backend.sftp.username"),
                );
            }
        }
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
            if get(key).is_some() {
                notes.push(FieldNote {
                    field: format!("secret/{secret_name}.{key}"),
                    disposition: Disposition::Unmappable { reason: why },
                });
            }
        }
        let plan = rename_plan(KopiaScheme::Sftp, data);
        let derived = build_derived(&plan, &derived_name, secret_name, data, &mut notes);
        // SFTP always points auth at the derived Secret (key data is content-
        // based there); emit it even when only KOPIA_SFTP_KEY_DATA remains for
        // the user to fill in. An empty derived Secret is still emitted so the
        // reference resolves.
        let derived = derived.or_else(|| Some((derived_name.clone(), BTreeMap::new())));
        (
            serde_json::json!({ "sftp": sftp }),
            KopiaScheme::Sftp,
            derived,
        )
    } else if let Some(rest) = url.strip_prefix("webdav://") {
        let (webdav_url, from_secret) = match get("WEBDAV_URL") {
            Some(u) if !u.is_empty() => (u.to_string(), true),
            _ => (format!("https://{rest}"), false),
        };
        if from_secret {
            note_mapped(
                &mut notes,
                format!("secret/{secret_name}.WEBDAV_URL"),
                format!("Repository/{repo_name}.spec.backend.webDav.url"),
            );
        } else {
            note_mapped(
                &mut notes,
                format!("KOPIA_REPOSITORY ({url})"),
                format!(
                    "Repository/{repo_name}.spec.backend.webDav.url (assumed https://; edit if \
                     the server is plain HTTP)"
                ),
            );
        }
        let plan = rename_plan(KopiaScheme::WebDav, data);
        let auth = if plan.is_empty() {
            in_place_auth.clone()
        } else {
            derived_auth.clone()
        };
        let webdav = serde_json::json!({ "url": webdav_url, "auth": auth });
        let derived = build_derived(&plan, &derived_name, secret_name, data, &mut notes);
        (
            serde_json::json!({ "webDav": webdav }),
            KopiaScheme::WebDav,
            derived,
        )
    } else if let Some(rest) = url.strip_prefix("rclone://") {
        let remote_path = match get("RCLONE_REMOTE_PATH") {
            Some(p) if !p.is_empty() => {
                note_mapped(
                    &mut notes,
                    format!("secret/{secret_name}.RCLONE_REMOTE_PATH"),
                    format!("Repository/{repo_name}.spec.backend.rclone.remotePath"),
                );
                p.to_string()
            }
            _ => rest.to_string(),
        };
        let mut rclone = serde_json::json!({ "remotePath": remote_path });
        let mut derived_map = BTreeMap::new();
        match get("RCLONE_CONFIG") {
            // An rclone.conf has ini section headers; a path does not.
            Some(cfg) if cfg.contains('[') => {
                derived_map.insert("KOPIA_RCLONE_CONFIG".to_string(), cfg.to_string());
                rclone["configSecretRef"] = serde_json::json!({ "name": derived_name });
                note_mapped(
                    &mut notes,
                    format!("secret/{secret_name}.RCLONE_CONFIG"),
                    format!(
                        "Secret/{derived_name}.KOPIA_RCLONE_CONFIG (+ \
                         Repository/{repo_name}.spec.backend.rclone.configSecretRef)"
                    ),
                );
            }
            Some(_) => {
                notes.push(FieldNote {
                    field: format!("secret/{secret_name}.RCLONE_CONFIG"),
                    disposition: Disposition::Unmappable {
                        reason: format!(
                            "looks like a file path, not rclone.conf content; put the config \
                             content under {derived_name}.KOPIA_RCLONE_CONFIG and set \
                             backend.rclone.configSecretRef"
                        ),
                    },
                });
            }
            None => {}
        }
        if get("RCLONE_EXE").is_some() {
            notes.push(FieldNote {
                field: format!("secret/{secret_name}.RCLONE_EXE"),
                disposition: Disposition::Ignored {
                    reason: "the kopiur mover image ships its own rclone binary".to_string(),
                },
            });
        }
        let derived = (!derived_map.is_empty()).then(|| (derived_name.clone(), derived_map));
        (
            serde_json::json!({ "rclone": rclone }),
            KopiaScheme::Rclone,
            derived,
        )
    } else {
        let scheme = url.split(':').next().unwrap_or(url);
        return Err(format!(
            "KOPIA_REPOSITORY {url:?}: scheme {scheme:?} is not translatable (supported: \
             s3/gcs/azure/b2/filesystem/sftp/webdav/rclone; no Google Drive); write the \
             kopiur Repository by hand"
        ));
    };

    if get("KOPIA_MANUAL_CONFIG").is_some() {
        notes.push(FieldNote {
            field: format!("secret/{secret_name}.KOPIA_MANUAL_CONFIG"),
            disposition: Disposition::Unmappable {
                reason: "raw kopia repository config has no kopiur equivalent; use SnapshotPolicy \
                         fields (compression, retention, …) or write the Repository by hand"
                    .to_string(),
            },
        });
    }
    // GCS: auth points at the derived Secret the user must complete; make sure
    // a (possibly empty) derived Secret rides along so the reference resolves.
    if matches!(scheme, KopiaScheme::Gcs) && derived.is_none() {
        derived = Some((derived_name, BTreeMap::new()));
    }

    Ok(KopiaBackendPlan {
        backend,
        scheme,
        derived_creds: derived,
        notes,
    })
}

/// Apply a [`rename_plan`] against the Secret data: build the derived Secret's
/// `stringData` and the per-key Mapped notes. Returns `None` when the plan is
/// empty (reference-in-place).
fn build_derived(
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

/// Translate one fork-kopia ReplicationSource into a SnapshotPolicy (+ optional
/// SnapshotSchedule), pinning the fork's snapshot identity so history continues
/// in the adopted repository. `repository_ref` is the kopiur repository the
/// policy points at.
pub fn translate_source(
    name: &str,
    namespace: &str,
    spec: &ReplicationSourceSpec,
    repository_ref: &serde_json::Value,
) -> Result<Translation, String> {
    let kopia = spec
        .kopia
        .as_ref()
        .ok_or_else(|| format!("ReplicationSource {namespace}/{name} has no spec.kopia block"))?;
    let mut t = Translation::default();

    let source_pvc = spec.source_pvc.clone().ok_or_else(|| {
        format!("ReplicationSource {namespace}/{name} has no spec.sourcePVC; nothing to back up")
    })?;
    t.mapped("spec.sourcePVC", "SnapshotPolicy.spec.sources[0].pvc.name");

    // --- identity continuity (the load-bearing part of kopia adoption) ---
    let (username, hostname) = fork_identity(
        name,
        namespace,
        kopia.username.as_deref(),
        kopia.hostname.as_deref(),
    );
    if kopia.username.as_deref().is_some_and(|u| !u.is_empty()) {
        t.mapped(
            "spec.kopia.username",
            "SnapshotPolicy.spec.identity.username (verbatim, as the fork used it)",
        );
    }
    if kopia.hostname.as_deref().is_some_and(|h| !h.is_empty()) {
        t.mapped(
            "spec.kopia.hostname",
            "SnapshotPolicy.spec.identity.hostname (verbatim, as the fork used it)",
        );
    }
    let source_path = kopia
        .source_path_override
        .clone()
        .unwrap_or_else(|| FORK_DEFAULT_SOURCE_PATH.to_string());
    if kopia.source_path_override.is_some() {
        t.mapped(
            "spec.kopia.sourcePathOverride",
            "SnapshotPolicy.spec.sources[0].sourcePathOverride",
        );
    }
    t.mapped(
        "(fork snapshot identity)",
        &format!(
            "SnapshotPolicy.spec.identity + sources[0].sourcePathOverride set to \
             {username}@{hostname}:{source_path}, so the existing snapshot history continues"
        ),
    );

    let mut policy_spec = serde_json::json!({
        "repository": repository_ref,
        "identity": { "username": username, "hostname": hostname },
        "sources": [ { "pvc": { "name": source_pvc }, "sourcePathOverride": source_path } ],
    });

    // copyMethod: ALWAYS emit an explicit value in the translated output — never leave
    // it absent, which would instead pick up kopiur's OWN copyMethod default (which can
    // change independently of what this fork source actually needs; it defaults to
    // `Snapshot` as of this release). VolSync `Snapshot`/`Clone` map 1:1; VolSync
    // `Direct`, `None`, and an absent field all mean "read the live PVC" in VolSync, so
    // they all translate to an explicit kopiur `Direct` — preserving the exact
    // fork-era behavior regardless of kopiur's current default.
    let raw_copy_method = kopia.copy_method.as_deref();
    let kopiur_method = match raw_copy_method {
        Some("Snapshot") => "Snapshot",
        Some("Clone") => "Clone",
        Some("Direct") | Some("None") | None => "Direct",
        Some(other) => {
            t.unmappable(
                "spec.kopia.copyMethod",
                &format!(
                    "unknown VolSync copyMethod {other:?}; set to an explicit copyMethod: Direct. \
                     Change it to Snapshot or Clone if this source needs CSI staging"
                ),
            );
            "Direct"
        }
    };
    policy_spec["copyMethod"] = serde_json::json!(kopiur_method);
    match raw_copy_method {
        // Recognized explicit value — a plain field mapping.
        Some("Snapshot") | Some("Clone") | Some("Direct") | Some("None") => {
            t.mapped("spec.kopia.copyMethod", "SnapshotPolicy.spec.copyMethod");
        }
        // Absent — VolSync's implicit live-read default, pinned explicitly so the
        // translated manifest is immune to kopiur's own copyMethod default changing.
        None => {
            t.mapped(
                "spec.kopia.copyMethod (absent; VolSync default is a live read)",
                "SnapshotPolicy.spec.copyMethod: Direct (set explicitly)",
            );
        }
        // Unknown value — already recorded as Unmappable above.
        Some(_) => {}
    }
    if let Some(class) = &kopia.volume_snapshot_class_name {
        policy_spec["volumeSnapshotClassName"] = serde_json::json!(class);
        t.mapped(
            "spec.kopia.volumeSnapshotClassName",
            "SnapshotPolicy.spec.volumeSnapshotClassName",
        );
    }

    // Retention: the fork's counts are already kopia GFS semantics.
    if let Some(retain) = &kopia.retain {
        let mut retention = serde_json::Map::new();
        let mut map = |t: &mut Translation, vs: &str, val: Option<u32>, kopiur: &str| {
            if let Some(v) = val {
                retention.insert(kopiur.to_string(), serde_json::json!(v));
                t.mapped(
                    &format!("spec.kopia.retain.{vs}"),
                    &format!("SnapshotPolicy.spec.retention.{kopiur}"),
                );
            }
        };
        map(&mut t, "latest", retain.latest, "keepLatest");
        map(&mut t, "hourly", retain.hourly, "keepHourly");
        map(&mut t, "daily", retain.daily, "keepDaily");
        map(&mut t, "weekly", retain.weekly, "keepWeekly");
        map(&mut t, "monthly", retain.monthly, "keepMonthly");
        map(&mut t, "yearly", retain.yearly, "keepAnnual");
        if !retention.is_empty() {
            policy_spec["retention"] = serde_json::Value::Object(retention);
        }
    }

    if let Some(compression) = &kopia.compression {
        policy_spec["compression"] = serde_json::json!({ "compressor": compression });
        t.mapped(
            "spec.kopia.compression",
            "SnapshotPolicy.spec.compression.compressor",
        );
    }
    if let Some(parallel) = kopia.parallelism {
        // The fork passes `kopia snapshot create --parallel=N` — kopia's
        // file-read parallelism, i.e. the upload policy's maxParallelFileReads.
        policy_spec["upload"] = serde_json::json!({ "maxParallelFileReads": parallel });
        t.mapped(
            "spec.kopia.parallelism",
            "SnapshotPolicy.spec.upload.maxParallelFileReads",
        );
    }
    if let Some(args) = &kopia.additional_args
        && !args.is_empty()
    {
        // #708: the webhook refuses an escape-hatch flag Kopiur models, owns or
        // forbids, so emitting one would only fail at `kubectl apply`. Refuse the
        // list up front with kopia-flag-table reasons instead.
        let refused = kopiur_api::kopia_flags::check_extra_args(
            kopiur_api::kopia_flags::KopiaCommand::PolicySet,
            args,
        );
        if refused.is_empty() {
            policy_spec["extraArgs"] = serde_json::json!(args);
            t.mapped("spec.kopia.additionalArgs", "SnapshotPolicy.spec.extraArgs");
        } else {
            let why: Vec<String> = refused.into_iter().map(|v| v.message).collect();
            t.unmappable(
                "spec.kopia.additionalArgs",
                &format!(
                    "dropped: kopiur refuses some of these kopia flags, so the list was not \
                     copied to SnapshotPolicy.spec.extraArgs: {}. Re-add the accepted ones by \
                     hand.",
                    why.join("; ")
                ),
            );
        }
    }

    // Mover knobs.
    let mut mover = serde_json::Map::new();
    let cache = map_mover_cache(
        &mut t,
        "SnapshotPolicy",
        ForkCache {
            capacity: kopia.cache_capacity.as_deref(),
            storage_class: kopia.cache_storage_class_name.as_deref(),
            metadata_mb: kopia.metadata_cache_size_limit_mb,
            content_mb: kopia.content_cache_size_limit_mb,
        },
    );
    if !cache.is_empty() {
        mover.insert("cache".into(), serde_json::Value::Object(cache));
    }
    if let Some(resources) = &kopia.mover_resources {
        mover.insert("resources".into(), resources.clone());
        t.mapped(
            "spec.kopia.moverResources",
            "SnapshotPolicy.spec.mover.resources",
        );
    }
    if let Some(sc) = &kopia.mover_security_context {
        mover.insert("podSecurityContext".into(), sc.clone());
        t.mapped(
            "spec.kopia.moverSecurityContext",
            "SnapshotPolicy.spec.mover.podSecurityContext",
        );
    }
    if !mover.is_empty() {
        policy_spec["mover"] = serde_json::Value::Object(mover);
    }

    // No kopiur equivalent / deliberately not carried.
    if let Some(actions) = &kopia.actions {
        for (field, present) in [
            ("beforeSnapshot", actions.before_snapshot.is_some()),
            ("afterSnapshot", actions.after_snapshot.is_some()),
        ] {
            if present {
                t.unmappable(
                    &format!("spec.kopia.actions.{field}"),
                    "the fork runs this in its mover pod; kopiur hooks (SnapshotPolicy.spec.hooks) \
                     run in the workload pod or as a Job, so rewrite it by hand",
                );
            }
        }
    }
    if kopia.policy_config.is_some() {
        t.unmappable(
            "spec.kopia.policyConfig",
            "kopiur has no raw policy-file passthrough; move the file's settings into \
             SnapshotPolicy fields (retention, compression, files, upload, extraArgs)",
        );
    }
    if kopia.mover_service_account.is_some() {
        t.unmappable(
            "spec.kopia.moverServiceAccount",
            "kopiur creates its own least-privilege mover ServiceAccount per namespace",
        );
    }
    if kopia.mover_pod_labels.is_some() {
        t.unmappable(
            "spec.kopia.moverPodLabels",
            "kopiur has no per-policy mover pod labels",
        );
    }
    if kopia.mover_affinity.is_some() {
        t.unmappable(
            "spec.kopia.moverAffinity",
            "set mover affinity on the Repository's spec.moverDefaults instead (it is \
             repository-wide)",
        );
    }
    if kopia.mover_volumes.is_some() {
        t.ignored(
            "spec.kopia.moverVolumes",
            "kopiur movers mount only source, cache, and repository volumes; a filesystem:// \
             repository PVC is carried into Repository.spec.backend.filesystem.volume",
        );
    }
    if kopia.custom_ca.is_some() {
        t.unmappable(
            "spec.kopia.customCA",
            "set the kopiur Repository's backend tls.caBundleRef (S3; a ConfigMap) instead",
        );
    }
    if let Some(class) = &kopia.storage_class_name {
        t.unmappable(
            "spec.kopia.storageClassName",
            &format!(
                "kopiur stages Snapshot/Clone copies with the source PVC's StorageClass; \
                 there is no per-policy override (was {class:?})"
            ),
        );
    }
    if kopia.access_modes.is_some() {
        t.unmappable(
            "spec.kopia.accessModes",
            "kopiur derives staging access modes from the source PVC",
        );
    }
    if kopia.cache_access_modes.is_some() {
        t.unmappable(
            "spec.kopia.cacheAccessModes",
            "the kopiur mover cache has no access-mode setting",
        );
    }
    if kopia.cleanup_cache_pvc.is_some() {
        t.ignored(
            "spec.kopia.cleanupCachePVC",
            "use mover.cache.mode instead (Ephemeral by default, or Persistent for a warm \
             cache)",
        );
    }

    t.objects.push(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": namespace },
        "spec": policy_spec,
    }));

    // --- SnapshotSchedule (cron trigger only) ---
    match spec.trigger.as_ref() {
        Some(trigger) if trigger.schedule.is_some() => {
            let cron = trigger.schedule.clone().expect("checked");
            t.mapped(
                "spec.trigger.schedule",
                "SnapshotSchedule.spec.schedule.cron",
            );
            t.objects.push(serde_json::json!({
                "apiVersion": kopiur_api::consts::API_VERSION,
                "kind": "SnapshotSchedule",
                "metadata": { "name": name, "namespace": namespace },
                "spec": {
                    "policyRef": { "name": name },
                    "schedule": { "cron": cron }
                }
            }));
        }
        Some(trigger) if trigger.manual.is_some() => {
            t.ignored(
                "spec.trigger.manual",
                "manual triggers map to `kubectl kopiur snapshot now --policy <name>`; \
                 no SnapshotSchedule emitted",
            );
        }
        _ => {
            t.ignored(
                "spec.trigger",
                "no trigger: no SnapshotSchedule emitted (run manually or add one later)",
            );
        }
    }

    Ok(t)
}

/// Translate one fork-kopia ReplicationDestination into a kopiur Restore.
/// Prefers a raw-identity source (`source.identity`, which needs
/// `spec.repository`) — the fork's `sourceIdentity` / explicit
/// `username`+`hostname` map directly. Without either, falls back to
/// `source.fromPolicy` against `policy_name` (the caller pairs it via the
/// shared Secret, exactly like the restic path).
pub fn translate_destination(
    name: &str,
    namespace: &str,
    spec: &ReplicationDestinationSpec,
    repository_ref: &serde_json::Value,
    policy_name: &str,
) -> Result<Translation, String> {
    let kopia = spec.kopia.as_ref().ok_or_else(|| {
        format!("ReplicationDestination {namespace}/{name} has no spec.kopia block")
    })?;
    let mut t = Translation::default();

    // --- pick the restore source form ---
    enum SourceForm {
        Identity {
            username: String,
            hostname: String,
            source_path: String,
        },
        FromPolicy,
    }
    let form = if let Some(si) = kopia
        .source_identity
        .as_ref()
        .filter(|si| si.source_name.as_deref().is_some_and(|n| !n.is_empty()))
    {
        let source_name = si.source_name.as_deref().expect("checked");
        let source_ns = si.source_namespace.as_deref().unwrap_or(namespace);
        let source_path = si
            .source_path_override
            .clone()
            .unwrap_or_else(|| FORK_DEFAULT_SOURCE_PATH.to_string());
        t.mapped(
            "spec.kopia.sourceIdentity",
            "Restore.spec.source.identity (fork-sanitized username/hostname + sourcePath)",
        );
        if si.source_pvc_name.is_some() {
            t.ignored(
                "spec.kopia.sourceIdentity.sourcePVCName",
                "only used by the fork to infer the path; kopiur sets sourcePath explicitly",
            );
        }
        SourceForm::Identity {
            username: sanitize_username(source_name),
            hostname: sanitize_hostname(source_ns, source_name),
            source_path,
        }
    } else {
        let user = kopia.username.as_deref().filter(|s| !s.is_empty());
        let host = kopia.hostname.as_deref().filter(|s| !s.is_empty());
        match (user, host) {
            (Some(u), Some(h)) => {
                t.mapped(
                    "spec.kopia.username/hostname",
                    "Restore.spec.source.identity (verbatim, as the fork used them)",
                );
                SourceForm::Identity {
                    username: u.to_string(),
                    hostname: h.to_string(),
                    source_path: FORK_DEFAULT_SOURCE_PATH.to_string(),
                }
            }
            (Some(_), None) | (None, Some(_)) => {
                t.unmappable(
                    "spec.kopia.username/hostname",
                    "the fork needs both username and hostname but only one is set; using \
                     fromPolicy instead",
                );
                SourceForm::FromPolicy
            }
            (None, None) => SourceForm::FromPolicy,
        }
    };

    let mut restore_spec = serde_json::json!({});
    match form {
        SourceForm::Identity {
            username,
            hostname,
            source_path,
        } => {
            let mut identity = serde_json::json!({
                "username": username,
                "hostname": hostname,
                "sourcePath": source_path,
            });
            if let Some(as_of) = &kopia.restore_as_of {
                identity["asOf"] = serde_json::json!(as_of);
                t.mapped(
                    "spec.kopia.restoreAsOf",
                    "Restore.spec.source.identity.asOf",
                );
            }
            if let Some(previous) = kopia.previous {
                identity["offset"] = serde_json::json!(previous);
                t.mapped("spec.kopia.previous", "Restore.spec.source.identity.offset");
            }
            // A raw-identity source REQUIRES spec.repository.
            restore_spec["repository"] = repository_ref.clone();
            restore_spec["source"] = serde_json::json!({ "identity": identity });
            // Fail-closed default for onMissingSnapshot: an explicit identity
            // restore should not silently no-op.
        }
        SourceForm::FromPolicy => {
            let mut from_policy = serde_json::json!({ "name": policy_name });
            if let Some(as_of) = &kopia.restore_as_of {
                from_policy["asOf"] = serde_json::json!(as_of);
                t.mapped(
                    "spec.kopia.restoreAsOf",
                    "Restore.spec.source.fromPolicy.asOf",
                );
            }
            if let Some(previous) = kopia.previous {
                from_policy["offset"] = serde_json::json!(previous);
                t.mapped(
                    "spec.kopia.previous",
                    "Restore.spec.source.fromPolicy.offset",
                );
            }
            restore_spec["source"] = serde_json::json!({ "fromPolicy": from_policy });
            restore_spec["policy"] = serde_json::json!({ "onMissingSnapshot": "Continue" });
        }
    }

    // --- target (same shape as the restic path) ---
    let target = match (&kopia.destination_pvc, &kopia.capacity) {
        (Some(existing), _) => {
            t.mapped(
                "spec.kopia.destinationPVC",
                "Restore.spec.target.pvcRef.name",
            );
            // Provisioning knobs are moot when restoring into an existing PVC.
            for (field, present) in [
                ("capacity", kopia.capacity.is_some()),
                ("accessModes", kopia.access_modes.is_some()),
                ("storageClassName", kopia.storage_class_name.is_some()),
            ] {
                if present {
                    t.ignored(
                        &format!("spec.kopia.{field}"),
                        "destinationPVC wins; the restore writes into that existing PVC",
                    );
                }
            }
            serde_json::json!({ "pvcRef": { "name": existing } })
        }
        (None, Some(capacity)) => {
            let mut pvc = serde_json::json!({
                "name": format!("{name}-restored"),
                "capacity": capacity,
            });
            t.mapped("spec.kopia.capacity", "Restore.spec.target.pvc.capacity");
            if let Some(modes) = &kopia.access_modes {
                crate::translate::map_access_modes(
                    &mut t,
                    &mut pvc,
                    "spec.kopia.accessModes",
                    modes,
                );
            }
            if let Some(class) = &kopia.storage_class_name {
                pvc["storageClassName"] = serde_json::json!(class);
                t.mapped(
                    "spec.kopia.storageClassName",
                    "Restore.spec.target.pvc.storageClassName",
                );
            }
            serde_json::json!({ "pvc": pvc })
        }
        (None, None) => {
            return Err(format!(
                "ReplicationDestination {namespace}/{name} has neither destinationPVC nor \
                 capacity; set one so kopiur knows where to restore"
            ));
        }
    };
    restore_spec["target"] = target;

    if let Some(enabled) = kopia.enable_file_deletion {
        restore_spec["options"] = serde_json::json!({ "enableFileDeletion": enabled });
        t.mapped(
            "spec.kopia.enableFileDeletion",
            "Restore.spec.options.enableFileDeletion",
        );
    }
    if let Some(shallow) = kopia.shallow {
        t.unmappable(
            "spec.kopia.shallow",
            &format!(
                "kopiur has no shallow restore (was {shallow}); pick the snapshot with \
                 asOf/offset or snapshotID instead"
            ),
        );
    }
    if let Some(method) = &kopia.copy_method {
        t.ignored(
            "spec.kopia.copyMethod",
            &format!(
                "kopiur restores write straight into the target PVC, so copyMethod \
                 ({method:?}) is not needed"
            ),
        );
    }

    // Destination mover cache knobs carry to the restore's mover.
    let cache = map_mover_cache(
        &mut t,
        "Restore",
        ForkCache {
            capacity: kopia.cache_capacity.as_deref(),
            storage_class: kopia.cache_storage_class_name.as_deref(),
            metadata_mb: kopia.metadata_cache_size_limit_mb,
            content_mb: kopia.content_cache_size_limit_mb,
        },
    );
    if !cache.is_empty() {
        restore_spec["mover"] = serde_json::json!({ "cache": serde_json::Value::Object(cache) });
    }
    if kopia.cleanup_cache_pvc.is_some() {
        t.ignored(
            "spec.kopia.cleanupCachePVC",
            "kopiur restore caches last one run (Ephemeral by default)",
        );
    }
    if kopia.custom_ca.is_some() {
        t.unmappable(
            "spec.kopia.customCA",
            "set the kopiur Repository's backend tls.caBundleRef (S3; a ConfigMap) instead",
        );
    }
    if spec.trigger.is_some() {
        t.ignored(
            "spec.trigger",
            "a kopiur Restore runs once; create a new Restore each time you restore",
        );
    }

    t.objects.push(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Restore",
        "metadata": { "name": name, "namespace": namespace },
        "spec": restore_spec,
    }));
    Ok(t)
}

#[cfg(test)]
mod tests;
