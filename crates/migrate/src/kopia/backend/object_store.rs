//! Bucket/container-addressed schemes: `s3://`, `gcs://`, `azure://`, `b2://`.

use super::super::creds::{KopiaScheme, build_derived, rename_plan};
use super::{SchemeCtx, SchemeOutput, note_ignored_url_path, split_bucket_only, truthy};
use crate::translate::Disposition;
use crate::translate::split_bucket_path;

/// `s3://bucket[/prefix]` — the only object-store scheme whose URL path IS
/// carried (as `prefix`).
pub(super) fn s3(ctx: &mut SchemeCtx<'_>, rest: &str) -> Result<SchemeOutput, String> {
    let (url_bucket, prefix) = split_bucket_path(rest);
    let (url, repo_name) = (ctx.url, ctx.repo_name);
    // KOPIA_S3_BUCKET beats the URL bucket (fork entry.sh precedence).
    let bucket = match ctx.get("KOPIA_S3_BUCKET") {
        Some(b) if !b.is_empty() => {
            ctx.map_secret_key(
                "KOPIA_S3_BUCKET",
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
    let mut s3 = serde_json::json!({ "bucket": bucket, "auth": ctx.in_place_auth });
    if let Some(p) = prefix {
        s3["prefix"] = serde_json::json!(p);
    }
    let mut disable_tls = s3_endpoint(ctx, &mut s3);
    for key in ["KOPIA_S3_DISABLE_TLS", "AWS_S3_DISABLE_TLS"] {
        if ctx.get(key).is_some_and(truthy) {
            disable_tls = true;
            ctx.map_secret_key(
                key,
                format!("Repository/{repo_name}.spec.backend.s3.tls.disableTls"),
            );
        }
    }
    if disable_tls {
        s3["tls"] = serde_json::json!({ "disableTls": true });
    }
    if let Some(key) = ctx.first_set(&["AWS_REGION", "AWS_DEFAULT_REGION"]) {
        s3["region"] = serde_json::json!(ctx.get(key).expect("checked"));
        ctx.map_secret_key(
            key,
            format!("Repository/{repo_name}.spec.backend.s3.region"),
        );
    }
    for key in [
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
    ] {
        if ctx.get(key).is_some() {
            ctx.map_secret_key(
                key,
                format!(
                    "referenced in place by Repository/{repo_name}.spec.backend.s3.auth.secretRef"
                ),
            );
        }
    }
    Ok((serde_json::json!({ "s3": s3 }), KopiaScheme::S3, None))
}

/// Carry the S3 endpoint (first of `KOPIA_S3_ENDPOINT`/`AWS_S3_ENDPOINT`) into
/// `s3.endpoint`, stripping the scheme. Returns `true` when the endpoint was
/// `http://` — plain HTTP means kopiur must disable TLS.
fn s3_endpoint(ctx: &mut SchemeCtx<'_>, s3: &mut serde_json::Value) -> bool {
    let Some(key) = ctx.first_set(&["KOPIA_S3_ENDPOINT", "AWS_S3_ENDPOINT"]) else {
        return false;
    };
    let raw = ctx.get(key).expect("checked");
    let (host, plain_http) = match raw.strip_prefix("http://") {
        Some(h) => (h, true),
        None => (raw.strip_prefix("https://").unwrap_or(raw), false),
    };
    s3["endpoint"] = serde_json::json!(host.trim_end_matches('/'));
    let repo_name = ctx.repo_name;
    ctx.map_secret_key(
        key,
        format!("Repository/{repo_name}.spec.backend.s3.endpoint"),
    );
    plain_http
}

/// `gcs://bucket[/path]` — path ignored (parity); auth always points at the
/// derived Secret, which must carry the service-account JSON content.
pub(super) fn gcs(ctx: &mut SchemeCtx<'_>, rest: &str) -> Result<SchemeOutput, String> {
    let (url_bucket, ignored_path) = split_bucket_only(rest);
    let (url, repo_name) = (ctx.url, ctx.repo_name);
    let bucket = match ctx.first_set(&["KOPIA_GCS_BUCKET", "GCS_BUCKET"]) {
        Some(key) => {
            ctx.map_secret_key(
                key,
                format!("Repository/{repo_name}.spec.backend.gcs.bucket (overrides URL bucket)"),
            );
            ctx.get(key).expect("checked").to_string()
        }
        None => url_bucket,
    };
    if bucket.is_empty() {
        return Err(format!(
            "KOPIA_REPOSITORY {url:?}: no bucket in the URL or KOPIA_GCS_BUCKET key"
        ));
    }
    if let Some(path) = ignored_path {
        note_ignored_url_path(&mut ctx.notes, url, &path, "gcs");
    }
    let gcs = serde_json::json!({ "bucket": bucket, "auth": ctx.derived_auth });
    let derived_name = ctx.derived_name.clone();
    ctx.note_secret_key(
        "GOOGLE_APPLICATION_CREDENTIALS",
        Disposition::Unmappable {
            reason: format!(
                "the fork stores a file path here; kopiur needs the service-account JSON \
                 content. Add it under {derived_name}.KOPIA_GCS_CREDENTIALS before applying"
            ),
        },
    );
    Ok((serde_json::json!({ "gcs": gcs }), KopiaScheme::Gcs, None))
}

/// `azure://container[/path]` — path ignored (parity); legacy `AZURE_ACCOUNT_*`
/// keys are renamed into a derived Secret, otherwise the fork Secret serves in
/// place.
pub(super) fn azure(ctx: &mut SchemeCtx<'_>, rest: &str) -> Result<SchemeOutput, String> {
    let (url_container, ignored_path) = split_bucket_only(rest);
    let (url, repo_name) = (ctx.url, ctx.repo_name);
    let container = match ctx.get("KOPIA_AZURE_CONTAINER") {
        Some(c) if !c.is_empty() => {
            ctx.map_secret_key(
                "KOPIA_AZURE_CONTAINER",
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
        note_ignored_url_path(&mut ctx.notes, url, &path, "azure");
    }
    let plan = rename_plan(KopiaScheme::Azure, ctx.data);
    if plan.is_empty() {
        for key in ["AZURE_STORAGE_KEY", "AZURE_STORAGE_SAS_TOKEN"] {
            if ctx.get(key).is_some() {
                ctx.map_secret_key(
                    key,
                    format!(
                        "referenced in place by \
                         Repository/{repo_name}.spec.backend.azure.auth.secretRef"
                    ),
                );
            }
        }
    }
    let auth = ctx.auth_for(plan.is_empty());
    let mut azure = serde_json::json!({ "container": container, "auth": auth });
    if let Some(key) = ctx.first_set(&["AZURE_ACCOUNT_NAME", "AZURE_STORAGE_ACCOUNT"]) {
        // kopia takes the account NAME as a backend field, not env.
        azure["storageAccount"] = serde_json::json!(ctx.get(key).expect("checked"));
        ctx.map_secret_key(
            key,
            format!("Repository/{repo_name}.spec.backend.azure.storageAccount"),
        );
    }
    let derived = build_derived(
        &plan,
        &ctx.derived_name,
        ctx.secret_name,
        ctx.data,
        &mut ctx.notes,
    );
    Ok((
        serde_json::json!({ "azure": azure }),
        KopiaScheme::Azure,
        derived,
    ))
}

/// `b2://bucket[/path]` — path ignored (parity); kopia's B2 env names differ
/// from the fork's, so present keys are renamed into a derived Secret.
pub(super) fn b2(ctx: &mut SchemeCtx<'_>, rest: &str) -> Result<SchemeOutput, String> {
    let (url_bucket, ignored_path) = split_bucket_only(rest);
    let (url, repo_name) = (ctx.url, ctx.repo_name);
    let bucket = match ctx.get("KOPIA_B2_BUCKET") {
        Some(b) if !b.is_empty() => {
            ctx.map_secret_key(
                "KOPIA_B2_BUCKET",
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
        note_ignored_url_path(&mut ctx.notes, url, &path, "b2");
    }
    let plan = rename_plan(KopiaScheme::B2, ctx.data);
    let auth = ctx.auth_for(plan.is_empty());
    let b2 = serde_json::json!({ "bucket": bucket, "auth": auth });
    let derived = build_derived(
        &plan,
        &ctx.derived_name,
        ctx.secret_name,
        ctx.data,
        &mut ctx.notes,
    );
    Ok((serde_json::json!({ "b2": b2 }), KopiaScheme::B2, derived))
}
