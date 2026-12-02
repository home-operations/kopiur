//! The read routes: a directory listing (`GET …/tree`) and a single-file
//! download (`GET …/file`), plus the response headers a download carries.

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};

use kopiur_kopia::model as kopia;
use kopiur_kopia::{DirEntry, ObjectId};
use kopiur_ops::browse::{SnapshotAccess, validate_rel_path, walk_to_dir, walk_to_file};
use kopiur_ui_model::views::{DirEntryView, DirListing, EntryKind};

use crate::AppState;
use crate::api::ops_ctx_in;
use crate::api::problem::{ApiError, problem};
use crate::auth::CurrentIdentity;
use crate::auth::csrf::require_same_site_navigation;
use crate::config::WireLimits;

use super::session_pool::session_info;

use super::live::{require_live_session, resolve_target};
use super::{
    CappedAccess, DEFAULT_TREE_LIMIT, MAX_TREE_LIMIT, catalog_error, listing_error, query_from,
};

/// `GET …/tree?path=&offset=&limit=`.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TreeQuery {
    /// Directory to list, relative to the snapshot root. Empty is the root.
    #[serde(default)]
    pub path: String,
    /// Index of the first entry to return.
    #[serde(default)]
    pub offset: usize,
    /// Maximum entries to return; clamped to [`MAX_TREE_LIMIT`].
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `GET …/file?path=`.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileQuery {
    /// File to download, relative to the snapshot root.
    pub path: String,
}

/// `GET /api/v1/snapshots/{namespace}/{name}/tree?path=&offset=&limit=` — one
/// page of a directory inside the snapshot.
///
/// Never starts a session (see the module docs).
pub(super) async fn tree(
    State(app): State<AppState>,
    CurrentIdentity(identity): CurrentIdentity,
    Path((namespace, name)): Path<(String, String)>,
    uri: Uri,
) -> Result<Json<DirListing>, ApiError> {
    let query: TreeQuery = query_from(&uri)?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_TREE_LIMIT)
        .min(MAX_TREE_LIMIT);
    let parts = validate_rel_path(&query.path)?;

    let ctx = ops_ctx_in(&app, &identity, &namespace)?;
    let target = resolve_target(&app.cfg, &ctx, &namespace, &name).await?;

    let live = require_live_session(&app, &ctx, &target, &namespace, &name).await?;
    // AFTER the readiness wait, immediately before the first exec. What the
    // permit bounds is concurrent kopia processes and apiserver websockets, and
    // a request waiting on `attach` is neither: it can block for up to
    // KOPIUR_UI_SESSION_READY_TIMEOUT (and, on one snapshot, behind the pool's
    // per-key single-flight lock), so taking the permit first let four idle
    // browser tabs spend a whole identity's exec budget while nothing was
    // running and answer the fifth with a 429 that was not true. The "permit
    // before exec" guarantee is what matters and it still holds — nothing below
    // this line reaches the session pod without one.
    let _permit = app.sessions.exec_permit(&identity.user, &app.metrics)?;

    let cap = app.cfg.manifest_max_bytes;
    let mut access = CappedAccess::new(live.session, cap);
    let root = access
        .snapshot_root(&target.kopia_snapshot_id)
        .await
        .map_err(|e| catalog_error(e, access.exceeded(), cap))?;
    let listing = list_at(&mut access, &root, &parts, query.offset, limit)
        .await
        .map_err(|e| listing_error(e, access.exceeded(), cap, &query.path))?;

    Ok(Json(DirListing {
        path: query.path,
        entries: listing.entries,
        total: listing.total,
        offset: query.offset,
        limit,
        session: session_info(&live.job, true, WireLimits::from_config(&app.cfg)),
    }))
}

/// `GET /api/v1/snapshots/{namespace}/{name}/file?path=` — stream one file out
/// of the snapshot.
///
/// A browser performs this as a top-level navigation, not a `fetch`, so the SPA
/// cannot attach the `X-Kopiur-Request` header the mutation gate looks for.
/// [`require_same_site_navigation`] is the check that applies to navigations
/// instead. It is a read, so that is the right shape — but it is a read that
/// costs a pod exec, hence the exec permit and the size caps.
pub(super) async fn download(
    State(app): State<AppState>,
    CurrentIdentity(identity): CurrentIdentity,
    Path((namespace, name)): Path<(String, String)>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, ApiError> {
    // The navigation check is the FIRST thing that runs, ahead of even parsing
    // the query string — hence `Uri` rather than the `Query` extractor, whose
    // rejection would otherwise answer a cross-site request with a 400 about
    // its parameters instead of the 403 it earned.
    require_same_site_navigation(&headers)?;
    let query: FileQuery = query_from(&uri)?;
    let parts = validate_rel_path(&query.path)?;

    let ctx = ops_ctx_in(&app, &identity, &namespace)?;
    let target = resolve_target(&app.cfg, &ctx, &namespace, &name).await?;
    let live = require_live_session(&app, &ctx, &target, &namespace, &name).await?;
    // After the readiness wait, before the first exec — see `tree`. The permit
    // this takes is handed to `stream_file` below and held for the whole
    // transfer, which is exactly the window the cap exists to bound.
    let permit = app.sessions.exec_permit(&identity.user, &app.metrics)?;

    let cap = app.cfg.manifest_max_bytes;
    let mut access = CappedAccess::new(live.session, cap);
    // Both walks buffer manifests through the same capped sink as `tree`, so
    // they must produce the same 422 — not the generic 500 a raw `StreamIo`
    // would map to. Downloading a file inside a directory too large to list
    // should say so, not say "this is a bug, report it".
    let root = access
        .snapshot_root(&target.kopia_snapshot_id)
        .await
        .map_err(|e| catalog_error(e, access.exceeded(), cap))?;
    let (oid, entry) = walk_to_file(&mut access, &root, &parts, &query.path)
        .await
        .map_err(|e| listing_error(e, access.exceeded(), cap, &query.path))?;
    let size = download_size(&entry, &query.path, app.cfg.download_max_bytes)?;

    let body = super::download::stream_file(
        access.into_session(),
        oid,
        size,
        permit,
        app.metrics.clone(),
        app.cfg.download_chunk_timeout,
    );
    Ok(download_response(&entry.name, size, body))
}

// --- the pure core ----------------------------------------------------------

/// One page of a directory: the entries plus how many the directory holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    /// The entries in this page, in kopia's manifest order.
    pub entries: Vec<DirEntryView>,
    /// How many entries the directory holds in total.
    pub total: usize,
}

/// Walk to `parts` below `root` and return one page of it.
///
/// Generic over [`SnapshotAccess`] so the walk, the entry mapping and the
/// pagination arithmetic are tested against a fake, with no cluster and no
/// session pod.
///
/// The root oid is a parameter rather than resolved here so the caller can tell
/// the two capped reads apart: resolving the root reads the repository's
/// *snapshot catalog*, while everything below reads *directory manifests*, and
/// when one of them is too big to buffer the remediation is completely
/// different (see [`catalog_error`] and [`listing_error`]).
///
/// An `offset` past the end is an empty page, not an error: a directory shrinks
/// between snapshots and between clicks, and a browser that has paged to the end
/// of yesterday's listing should see "nothing here", not a failure.
pub async fn list_at<A: SnapshotAccess + ?Sized>(
    access: &mut A,
    root: &ObjectId,
    parts: &[String],
    offset: usize,
    limit: usize,
) -> Result<Page, A::Error> {
    let (_oid, manifest) = walk_to_dir(access, root, parts).await?;
    let total = manifest.entries.len();
    let entries = manifest
        .entries
        .iter()
        .skip(offset)
        .take(limit)
        .map(entry_view)
        .collect();
    Ok(Page { entries, total })
}

/// Map one kopia manifest entry onto the wire type.
///
/// The `match` is exhaustive over the entry types kopia documents plus an
/// `Other { raw }` catch-all that carries the string through verbatim — so a
/// socket, a device node, or a type a future kopia introduces renders as
/// something the SPA can name, instead of being silently shown as a file the
/// user then tries to download.
pub fn entry_view(entry: &DirEntry) -> DirEntryView {
    let kind = match entry.kind() {
        kopia::EntryKind::File => EntryKind::File,
        kopia::EntryKind::Dir => EntryKind::Dir,
        kopia::EntryKind::Symlink => EntryKind::Symlink,
        kopia::EntryKind::Other(raw) => EntryKind::Other { raw },
    };
    DirEntryView {
        name: entry.name.clone(),
        kind,
        size: entry.display_size(),
        mtime: entry.mtime.clone(),
        mode: entry.mode.clone(),
    }
}

/// The `Content-Disposition` for a downloaded file.
///
/// RFC 5987 `filename*=UTF-8''…` only, with no plain `filename=` fallback: every
/// browser that matters has understood the extended form for a decade, and the
/// plain form is exactly where header injection and path traversal live. The
/// value is derived, never echoed —
///
/// * only the **basename** survives, so `../../etc/passwd` saves as `passwd`;
/// * control characters (CR/LF included) are dropped, so a crafted filename
///   cannot split the header;
/// * `"` is dropped, so it cannot end the quoted form some clients still parse;
/// * everything outside RFC 5987's `attr-char` set is percent-encoded, which
///   covers spaces, `%`, `;`, and every non-ASCII byte.
///
/// A name that is empty once sanitized becomes `download`, because a browser
/// given an empty filename invents one from the URL — which is the snapshot's
/// path.
pub fn content_disposition(name: &str) -> HeaderValue {
    let base = name.rsplit('/').next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '"')
        .collect();
    let cleaned = cleaned.trim();
    let encoded = if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "download".to_string()
    } else {
        percent_encode_attr(cleaned)
    };
    let value = format!("attachment; filename*=UTF-8''{encoded}");
    // Every byte is now ASCII and non-control, so this cannot fail; degrade to a
    // bare `attachment` rather than panic inside a handler if it somehow does.
    HeaderValue::from_str(&value).unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

/// Percent-encode everything outside RFC 5987's `attr-char`.
///
/// `attr-char` is `ALPHA / DIGIT / "!" / "#" / "$" / "&" / "+" / "-" / "." /
/// "^" / "_" / "`" / "|" / "~"`. Deliberately hand-rolled rather than pulled
/// from a crate: the set is five lines, and the whole point of this function is
/// that its behaviour is legible next to the test that pins it.
fn percent_encode_attr(s: &str) -> String {
    const SAFE: &[u8] = b"!#$&+-.^_`|~";
    let mut out = String::with_capacity(s.len());
    for byte in s.as_bytes() {
        if byte.is_ascii_alphanumeric() || SAFE.contains(byte) {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The response headers a download carries, beside the streamed body.
///
/// `Content-Length` is the size the snapshot recorded, committed before a byte
/// is read — see [`download`] for why that is a contract the body is then held
/// to. `nosniff` and the octet-stream type keep a `.html` in a backup from being
/// rendered as a page on the UI's own origin; `no-store` keeps a file a caller
/// was allowed to read once out of a shared cache.
pub(super) fn download_response(name: &str, size: u64, body: Body) -> Response {
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (header::CONTENT_DISPOSITION, content_disposition(name)),
            (
                header::CONTENT_LENGTH,
                HeaderValue::from_str(&size.to_string())
                    .unwrap_or_else(|_| HeaderValue::from_static("0")),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        body,
    )
        .into_response()
}

/// The byte count a download will promise, or the reason there is none.
///
/// Both refusals happen *before* any bytes move, which is the only useful time
/// for them: a 413 discovered halfway through is a truncated file with a 200.
pub fn download_size(entry: &DirEntry, path: &str, max: u64) -> Result<u64, ApiError> {
    let Some(size) = entry.size.filter(|s| *s >= 0) else {
        return Err(problem(
            422,
            "download-size-unknown",
            format!("The snapshot records no size for {path}."),
            "The UI needs the size up front so a cut-off download is never saved silently.",
            format!("read it with `kubectl kopiur cat {path}`"),
        ));
    };
    let size = size as u64;
    if size > max {
        return Err(problem(
            413,
            "download-too-large",
            format!("{path} is {size} bytes, above this deployment's download limit of {max}."),
            "The limit caps what one download costs the UI and session pods.",
            format!("use `kubectl kopiur download {path}`, or raise KOPIUR_UI_MAX_DOWNLOAD_BYTES"),
        ));
    }
    Ok(size)
}

// --- the session transport --------------------------------------------------
