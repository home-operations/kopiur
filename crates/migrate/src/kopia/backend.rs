//! Fork `KOPIA_REPOSITORY` URL (+ Secret backend keys) → kopiur `spec.backend`.
//!
//! [`backend_from_kopia_repository`] is a thin dispatcher: it picks the scheme
//! handler by URL prefix, then applies the cross-scheme accounting. Each
//! scheme's translation lives in [`object_store`] (s3/gcs/azure/b2) or
//! [`path_store`] (filesystem/sftp/webdav/rclone).

mod object_store;
mod path_store;

use std::collections::BTreeMap;

use kopiur_api::backend::ServerUrl;

use super::creds::KopiaScheme;
use crate::translate::{Disposition, FieldNote};
use crate::volsync_types::MoverVolume;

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

/// A derived Secret to emit: (`name`, `stringData`).
type DerivedCreds = Option<(String, BTreeMap<String, String>)>;

/// What one scheme handler produces: the externally-tagged backend JSON, the
/// scheme it selected, and the derived rename-Secret (if any).
type SchemeOutput = (serde_json::Value, KopiaScheme, DerivedCreds);

/// One scheme handler: `rest` is the URL with its `<scheme>://` prefix removed.
type SchemeHandler = fn(&mut SchemeCtx<'_>, &str) -> Result<SchemeOutput, String>;

/// URL prefix → handler. Order is irrelevant (the prefixes are disjoint), but
/// it mirrors the fork's `entry.sh` case order for easy cross-reading.
const SCHEMES: [(&str, SchemeHandler); 8] = [
    ("s3://", object_store::s3),
    ("gcs://", object_store::gcs),
    ("azure://", object_store::azure),
    ("b2://", object_store::b2),
    ("filesystem://", path_store::filesystem),
    ("sftp://", path_store::sftp),
    ("webdav://", path_store::webdav),
    ("rclone://", path_store::rclone),
];

/// Shared state every scheme handler reads from and records accounting into.
struct SchemeCtx<'a> {
    url: &'a str,
    secret_name: &'a str,
    repo_name: &'a str,
    data: &'a BTreeMap<String, String>,
    mover_volumes: Option<&'a [MoverVolume]>,
    /// `<secret>-kopiur-creds`: the derived rename-Secret's name.
    derived_name: String,
    /// `auth` pointing at the fork Secret itself.
    in_place_auth: serde_json::Value,
    /// `auth` pointing at the derived rename-Secret.
    derived_auth: serde_json::Value,
    notes: Vec<FieldNote>,
}

impl<'a> SchemeCtx<'a> {
    fn new(input: &KopiaBackendInput<'a>) -> Self {
        let derived_name = format!("{}-kopiur-creds", input.secret_name);
        Self {
            url: input.url,
            secret_name: input.secret_name,
            repo_name: input.repo_name,
            data: input.data,
            mover_volumes: input.mover_volumes,
            in_place_auth: serde_json::json!({ "secretRef": { "name": input.secret_name } }),
            derived_auth: serde_json::json!({ "secretRef": { "name": derived_name } }),
            derived_name,
            notes: Vec::new(),
        }
    }

    /// A Secret key's value (borrowed from the Secret data, not from `self`, so
    /// call sites can push notes while holding it).
    fn get(&self, key: &str) -> Option<&'a str> {
        self.data.get(key).map(String::as_str)
    }

    /// The first of `keys` present with a non-empty value.
    fn first_set(&self, keys: &[&'static str]) -> Option<&'static str> {
        keys.iter()
            .copied()
            .find(|k| self.get(k).is_some_and(|v| !v.is_empty()))
    }

    /// Record `secret/<secret>.<key>` as Mapped to `to`.
    fn map_secret_key(&mut self, key: &str, to: String) {
        let field = format!("secret/{}.{key}", self.secret_name);
        note_mapped(&mut self.notes, field, to);
    }

    /// Record `secret/<secret>.<key>` with `disposition`.
    fn note_secret_key(&mut self, key: &str, disposition: Disposition) {
        self.notes.push(FieldNote {
            field: format!("secret/{}.{key}", self.secret_name),
            disposition,
        });
    }

    /// `in_place_auth` when the rename plan is empty, else `derived_auth`.
    fn auth_for(&self, plan_is_empty: bool) -> serde_json::Value {
        if plan_is_empty {
            self.in_place_auth.clone()
        } else {
            self.derived_auth.clone()
        }
    }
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
fn truthy(v: &str) -> bool {
    matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes")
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

/// The error for a URL whose scheme no handler claims.
fn unsupported_scheme(url: &str) -> String {
    let scheme = url.split(':').next().unwrap_or(url);
    format!(
        "KOPIA_REPOSITORY {url:?}: scheme {scheme:?} is not translatable (supported: \
         s3/gcs/azure/b2/filesystem/sftp/webdav/rclone; no Google Drive); write the \
         kopiur Repository by hand"
    )
}

/// The error for a URL that names a kopia repository server. Kopiur can use one, but
/// not from what the fork's Secret holds: it has no login, and no way to verify the
/// certificate.
///
/// The URL is only repeated when it is a valid server address, because an invalid one
/// may hold a password.
fn kopia_server(url: &str) -> String {
    let server = match ServerUrl::parse(url) {
        Ok(address) => format!("{:?} is a kopia repository server", address.as_str()),
        Err(why) => format!(
            "this is a kopia repository server, at an address kopiur does not accept ({why})"
        ),
    };
    format!(
        "KOPIA_REPOSITORY: {server}. Kopiur can use one, but the Secret does not say which user \
         to log in as or how to verify the server's certificate; write the kopiur Repository \
         by hand, with spec.backend.kopiaServer (url, trust, login) and without spec.encryption"
    )
}

/// Parse a fork `KOPIA_REPOSITORY` URL (+ the Secret's backend env keys) into a
/// kopiur Backend plan. The fork's URL forms are kopia-native (`s3://bucket`),
/// NOT restic's (`s3:endpoint/bucket`) — see the fork's `mover-kopia/entry.sh`.
/// Secret keys can override URL parts (notably `KOPIA_S3_BUCKET` beats the URL
/// bucket); each consumed key gets an accounting note.
pub fn backend_from_kopia_repository(
    input: &KopiaBackendInput<'_>,
) -> Result<KopiaBackendPlan, String> {
    let url = input.url;
    let Some((rest, handler)) = SCHEMES
        .iter()
        .find_map(|(prefix, handler)| url.strip_prefix(prefix).map(|rest| (rest, *handler)))
    else {
        // `http` too: kopia speaks only TLS to a server, and says so better here.
        return Err(match url.split_once("://") {
            Some(("https" | "http", _)) => kopia_server(url),
            Some(_) | None => unsupported_scheme(url),
        });
    };
    let mut ctx = SchemeCtx::new(input);
    let (backend, scheme, mut derived) = handler(&mut ctx, rest)?;

    if ctx.get("KOPIA_MANUAL_CONFIG").is_some() {
        ctx.note_secret_key(
            "KOPIA_MANUAL_CONFIG",
            Disposition::Unmappable {
                reason: "raw kopia repository config has no kopiur equivalent; use SnapshotPolicy \
                         fields (compression, retention, …) or write the Repository by hand"
                    .to_string(),
            },
        );
    }
    // GCS: auth points at the derived Secret the user must complete; make sure
    // a (possibly empty) derived Secret rides along so the reference resolves.
    if matches!(scheme, KopiaScheme::Gcs) && derived.is_none() {
        derived = Some((ctx.derived_name, BTreeMap::new()));
    }

    Ok(KopiaBackendPlan {
        backend,
        scheme,
        derived_creds: derived,
        notes: ctx.notes,
    })
}
