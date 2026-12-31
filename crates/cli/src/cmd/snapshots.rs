//! `kubectl kopiur snapshots list` — a richer `kubectl get snapshots`: policy,
//! origin, size, and file counts in one view, filterable by policy/origin/
//! repository, across namespaces with `-A`.
//!
//! The selection half (filters, matchers, ordering, the list call) lives in
//! `kopiur_ops::snapshots`; what stays here is the table this command draws.

use chrono::{DateTime, Utc};
use kopiur_api::common::{PhaseLabel, repo_key};
use kopiur_api::{Origin, Snapshot, SnapshotPhase, SnapshotStats};
use kopiur_ops::snapshots::{
    LoginRepositories, RepoFilter, SnapshotListFilter, label_selector, list_snapshots,
    load_login_repositories, matches_repository, meta_time, resolve_repo_filter_for,
};
use kube::ResourceExt;

use crate::cli::SnapshotsListArgs;
use crate::context::{KubeCtx, Scope};
use crate::error::CliError;
use crate::output::{
    EMPTY_CELL, OutputFormat, Structured, Table, human_age, human_bytes, structured,
};

/// The table headers, in render order. `namespaced` adds the NAMESPACE column
/// (for `-A`), `wide` appends the detail columns.
pub fn headers(all_namespaces: bool, wide: bool) -> Vec<&'static str> {
    let mut h = vec!["NAME"];
    if all_namespaces {
        h.push("NAMESPACE");
    }
    h.extend([
        "POLICY",
        "ORIGIN",
        "PHASE",
        "SNAPSHOT-ID",
        "SIZE",
        "FILES",
        "START",
        "AGE",
    ]);
    if wide {
        h.extend([
            "IDENTITY",
            "DELETION-POLICY",
            "PINNED",
            "RECORDED",
            "DESCRIPTION",
            "COPIED-FROM",
        ]);
    }
    h
}

/// Render `status.recorded` as a compact `uid:gid` cell (`-` per missing part;
/// the whole cell empty when nothing was recorded). The recorded identity is
/// what a Phase-3 restore will reproduce, so surfacing it here is what makes
/// the feature visible from the plugin at all.
fn recorded_cell(status: Option<&kopiur_api::SnapshotStatus>) -> String {
    match status.and_then(|s| s.recorded.as_ref()) {
        None => EMPTY_CELL.into(),
        Some(rec) => {
            let part = |v: Option<i64>| v.map_or_else(|| EMPTY_CELL.into(), |n| n.to_string());
            format!("{}:{}", part(rec.uid), part(rec.gid))
        }
    }
}

/// The kopia description, truncated for the table (full value via `-o yaml`).
fn description_cell(status: Option<&kopiur_api::SnapshotStatus>) -> String {
    const MAX: usize = 40;
    match status
        .and_then(|s| s.snapshot.as_ref())
        .and_then(|i| i.description.as_deref())
    {
        None => EMPTY_CELL.into(),
        Some(d) if d.chars().count() <= MAX => d.to_string(),
        Some(d) => {
            let cut: String = d.chars().take(MAX - 1).collect();
            format!("{cut}…")
        }
    }
}

/// `status.copiedFrom` as a `<repo_key>:<sourceManifestId>` cell — the
/// replication lineage of an `origin: replicated` row (which SOURCE repository
/// it was migrated from and which manifest it corresponds to there). The
/// repository is named by [`repo_key`] (`Repository/<ns>/<name>`, an absent ref
/// namespace being the Snapshot's own), the console's rendering, so two
/// same-named repositories in different namespaces stay distinguishable under
/// `-A`. The named CLI consumer of `Snapshot.status.copiedFrom`; empty on every
/// other origin. Full detail (including the preserved `startTime`) stays
/// available via `-o yaml`.
fn copied_from_cell(status: Option<&kopiur_api::SnapshotStatus>, snapshot_ns: &str) -> String {
    match status.and_then(|s| s.copied_from.as_ref()) {
        None => EMPTY_CELL.into(),
        Some(cf) => format!(
            "{}:{}",
            repo_key(&cf.repository, snapshot_ns),
            cf.source_manifest_id
        ),
    }
}

/// The identity the policy goes by, with the recorded one behind it where that
/// differs: `restore --identity` takes the recorded one.
fn identity_cell(snap: &Snapshot, logins: &LoginRepositories) -> String {
    let Some(info) = snap.status.as_ref().and_then(|s| s.snapshot.as_ref()) else {
        return EMPTY_CELL.into();
    };
    let owner_ns = snap.metadata.namespace.as_deref().unwrap_or_default();
    let repository = kopiur_api::snapshot::repository_ref_for(snap);
    let shown = logins.show(repository.as_ref(), owner_ns, &info.identity);
    match shown.recorded {
        Some(recorded) => format!("{} (recorded as {recorded})", shown.identity),
        None => shown.identity,
    }
}

fn origin_cell(origin: Option<Origin>) -> String {
    match origin {
        Some(Origin::Scheduled) => "scheduled".into(),
        Some(Origin::Manual) => "manual".into(),
        Some(Origin::Discovered) => "discovered".into(),
        Some(Origin::Adopted) => "adopted".into(),
        Some(Origin::Replicated) => "replicated".into(),
        None => EMPTY_CELL.into(),
    }
}

fn phase_cell(phase: Option<&SnapshotPhase>) -> String {
    phase.map_or_else(|| EMPTY_CELL.into(), |p| p.label().to_string())
}

/// One table row for a Snapshot. Pure; `now` is injected for a deterministic AGE.
pub fn row(
    snap: &Snapshot,
    now: DateTime<Utc>,
    all_namespaces: bool,
    wide: bool,
    logins: &LoginRepositories,
) -> Vec<String> {
    let status = snap.status.as_ref();
    // Shared with the web UI so one row cannot name two different policies
    // depending on which front end drew it.
    let policy = kopiur_ops::snapshots::policy_of(snap)
        .map_or_else(|| EMPTY_CELL.to_string(), |p| p.to_string());
    let stats = status.and_then(|s| s.stats.as_ref());
    let size = stats
        .and_then(|s| s.size_bytes)
        .map_or_else(|| EMPTY_CELL.into(), human_bytes);
    // Shared with the web UI and the file-count metric (unknown != 0).
    let files = stats
        .and_then(SnapshotStats::total_files)
        .map_or_else(|| EMPTY_CELL.into(), |n| n.to_string());
    let start = status
        .and_then(|s| s.timing.as_ref())
        .and_then(|t| t.start_time.clone())
        .unwrap_or_else(|| EMPTY_CELL.into());
    let age = snap
        .metadata
        .creation_timestamp
        .as_ref()
        .and_then(meta_time)
        .map_or_else(|| EMPTY_CELL.into(), |t| human_age(t, now));

    let mut cells = vec![snap.name_any()];
    if all_namespaces {
        cells.push(
            snap.metadata
                .namespace
                .clone()
                .unwrap_or_else(|| EMPTY_CELL.into()),
        );
    }
    cells.extend([
        policy,
        origin_cell(status.and_then(|s| s.origin)),
        phase_cell(status.and_then(|s| s.phase.as_ref())),
        status
            .and_then(|s| s.snapshot.as_ref())
            .map(|i| i.kopia_snapshot_id.clone())
            .unwrap_or_else(|| EMPTY_CELL.into()),
        size,
        files,
        start,
        age,
    ]);
    if wide {
        let deletion = snap
            .spec
            .deletion_policy
            .map(|d| {
                match d {
                    kopiur_api::DeletionPolicy::Delete => "delete",
                    kopiur_api::DeletionPolicy::Retain => "retain",
                    kopiur_api::DeletionPolicy::Orphan => "orphan",
                }
                .to_string()
            })
            .unwrap_or_else(|| EMPTY_CELL.into());
        let pinned = status
            .and_then(|s| s.pinned)
            .map_or_else(|| EMPTY_CELL.into(), |p| p.to_string());
        cells.extend([
            identity_cell(snap, logins),
            deletion,
            pinned,
            recorded_cell(status),
            description_cell(status),
            copied_from_cell(
                status,
                snap.metadata.namespace.as_deref().unwrap_or_default(),
            ),
        ]);
    }
    cells
}

/// Resolve the `snapshots list` flags into an optional [`RepoFilter`].
async fn resolve_repo_filter(
    ctx: &KubeCtx,
    args: &SnapshotsListArgs,
) -> Result<Option<RepoFilter>, CliError> {
    let Some(name) = &args.repository else {
        return Ok(None);
    };
    let filter = resolve_repo_filter_for(
        ctx,
        name,
        args.repository_kind.into(),
        args.repository_namespace.as_deref(),
    )
    .await?;
    Ok(Some(filter))
}

/// Run `snapshots list` and render for the requested format.
pub async fn list(
    ctx: &KubeCtx,
    args: &SnapshotsListArgs,
    output: OutputFormat,
    now: DateTime<Utc>,
) -> Result<String, CliError> {
    let repo_filter = resolve_repo_filter(ctx, args).await?;

    let filter = SnapshotListFilter {
        policy: args.policy.clone(),
        origin: args.origin.map(Origin::from),
    };
    let selector = label_selector(&filter);
    let snaps: Vec<Snapshot> = list_snapshots(ctx, selector.as_deref())
        .await?
        .into_iter()
        .filter(|s| {
            repo_filter
                .as_ref()
                .is_none_or(|f| matches_repository(s, f))
        })
        .collect();

    // Only the wide table shows an identity.
    let logins = match output {
        OutputFormat::Wide => load_login_repositories(ctx, &snaps).await,
        OutputFormat::Table | OutputFormat::Yaml | OutputFormat::Json | OutputFormat::Name => {
            LoginRepositories::default()
        }
    };
    render_list(&snaps, &ctx.scope, output, now, &logins)
}

/// The snapshots wrapped as a `v1/List`, like `kubectl get -o yaml|json`.
fn v1_list(snaps: &[Snapshot]) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "v1",
        "kind": "List",
        "items": snaps,
    })
}

/// Render the filtered, sorted list. Pure.
pub fn render_list(
    snaps: &[Snapshot],
    scope: &Scope,
    output: OutputFormat,
    now: DateTime<Utc>,
    logins: &LoginRepositories,
) -> Result<String, CliError> {
    let all_namespaces = matches!(scope, Scope::All);
    match output {
        OutputFormat::Table | OutputFormat::Wide => {
            if snaps.is_empty() {
                return Ok(match scope {
                    Scope::All => "No snapshots found.\n".to_string(),
                    Scope::Namespace(ns) => format!("No snapshots found in namespace {ns}.\n"),
                });
            }
            let wide = matches!(output, OutputFormat::Wide);
            let mut table = Table::new(headers(all_namespaces, wide));
            for snap in snaps {
                table.push(row(snap, now, all_namespaces, wide, logins));
            }
            Ok(table.render())
        }
        OutputFormat::Yaml => structured(&v1_list(snaps), Structured::Yaml, "snapshot list"),
        OutputFormat::Json => structured(&v1_list(snaps), Structured::Json, "snapshot list"),
        OutputFormat::Name => Ok(snaps
            .iter()
            .map(|s| format!("snapshot.{}/{}\n", kopiur_api::GROUP, s.name_any()))
            .collect()),
    }
}

#[cfg(test)]
mod tests;
