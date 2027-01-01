//! `kubectl kopiur status` — a one-screen health overview: repositories (with
//! readiness detail), policies (last snapshot / last verify / last run /
//! manual trigger), schedules (last / next fire, failure streak, last run),
//! maintenance (each track's latest outcome), and in-flight or stalled work.
//!
//! The cross-CRD join that produces the report lives in `kopiur_ops::status`;
//! what stays here is how this command renders it.

use chrono::{DateTime, Utc};
use kopiur_api::common::PhaseLabel;
use kopiur_api::repository::CatalogCoverage;
use kopiur_ops::snapshots::resolve_repo_filter_for;
use kopiur_ops::status::{StatusReport, build_report, gather};

use crate::cli::StatusArgs;
use crate::context::KubeCtx;
use crate::error::CliError;
use crate::output::{
    EMPTY_CELL, OutputFormat, Structured, Table, human_age, not_a_resource, structured,
};

/// The DISCOVERED cell: the catalog count, followed by the scan's coverage when
/// it is anything but `Complete` (e.g. `7836 (partial)`), so a capped or
/// partial catalog is visible at a glance. `-` when never scanned. Pure.
fn discovered_cell(discovered: Option<i64>, coverage: Option<&CatalogCoverage>) -> String {
    let Some(count) = discovered else {
        return EMPTY_CELL.into();
    };
    match coverage {
        None | Some(CatalogCoverage::Complete) => count.to_string(),
        Some(
            c @ (CatalogCoverage::Capped | CatalogCoverage::Partial | CatalogCoverage::Unknown(_)),
        ) => {
            format!("{count} ({})", c.label().to_lowercase())
        }
    }
}

/// The LAST-RUN cell: the `LastRunSucceeded` verdict, `-` before any run
/// completed. Pure.
fn last_run_cell(succeeded: Option<bool>) -> String {
    match succeeded {
        Some(true) => "ok".into(),
        Some(false) => "FAILED".into(),
        None => EMPTY_CELL.into(),
    }
}

/// The TRIGGER cell: the recorded manual-trigger run's phase, marked
/// `(old token)` once the spec no longer asks for that token. Pure.
fn trigger_cell(phase: Option<&str>, in_force: Option<bool>) -> String {
    match (phase, in_force) {
        (None, _) => EMPTY_CELL.into(),
        (Some(p), Some(false)) => format!("{p} (old token)"),
        (Some(p), Some(true) | None) => p.to_string(),
    }
}

/// Render the report as the human one-screen overview. Pure.
pub fn render(report: &StatusReport, now: DateTime<Utc>) -> String {
    let mut out = String::new();

    out.push_str("REPOSITORIES\n");
    if report.repositories.is_empty() {
        out.push_str("  (none)\n");
    } else {
        let mut t = Table::new(vec![
            "KIND",
            "NAME",
            "NAMESPACE",
            "PHASE",
            "BACKEND",
            "MODE",
            "SUSPENDED",
            "MAINTENANCE",
            "CLUSTER",
            "FOREIGN",
            "DISCOVERED",
        ]);
        for r in &report.repositories {
            t.push(vec![
                r.kind.to_string(),
                r.name.clone(),
                r.namespace.clone().unwrap_or_else(|| EMPTY_CELL.into()),
                r.phase.clone(),
                r.backend.clone(),
                r.mode.clone(),
                r.suspended.to_string(),
                r.maintenance.clone(),
                r.cluster.clone().unwrap_or_else(|| EMPTY_CELL.into()),
                r.foreign_snapshots
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| EMPTY_CELL.into()),
                discovered_cell(r.discovered, r.coverage.as_ref()),
            ]);
        }
        out.push_str(&t.render());
        for r in &report.repositories {
            if let Some(problem) = &r.problem {
                out.push_str(&format!("  ! {}/{}: {}\n", r.kind, r.name, problem));
            }
        }
    }

    out.push_str("\nPOLICIES\n");
    if report.policies.is_empty() {
        out.push_str("  (none)\n");
    } else {
        let mut t = Table::new(vec![
            "NAME",
            "NAMESPACE",
            "REPOSITORY",
            "SUSPENDED",
            "LAST-SNAPSHOT",
            "LAST-VERIFIED",
            "LAST-RUN",
            "TRIGGER",
        ]);
        for p in &report.policies {
            t.push(vec![
                p.name.clone(),
                p.namespace.clone(),
                p.repository.clone(),
                p.suspended.to_string(),
                humanize_rfc3339(p.last_snapshot.as_deref(), now),
                humanize_rfc3339(p.last_verified.as_deref(), now),
                last_run_cell(p.last_run_succeeded),
                trigger_cell(p.trigger_phase.as_deref(), p.trigger_in_force),
            ]);
        }
        out.push_str(&t.render());
        for p in &report.policies {
            if let Some(problem) = &p.last_run_problem {
                out.push_str(&format!(
                    "  ! SnapshotPolicy {}/{}: last run failed: {}\n",
                    p.namespace, p.name, problem
                ));
            }
        }
    }

    out.push_str("\nSCHEDULES\n");
    if report.schedules.is_empty() {
        out.push_str("  (none)\n");
    } else {
        let mut t = Table::new(vec![
            "NAME",
            "NAMESPACE",
            "POLICY",
            "CRON",
            "SUSPENDED",
            "LAST-FIRE",
            "NEXT-FIRE",
            "FAILURES",
            "LAST-RUN",
        ]);
        for s in &report.schedules {
            t.push(vec![
                s.name.clone(),
                s.namespace.clone(),
                s.policy.clone(),
                s.cron.clone(),
                s.suspended.to_string(),
                humanize_rfc3339(s.last_fire.as_deref(), now),
                s.next_fire.clone().unwrap_or_else(|| EMPTY_CELL.into()),
                s.consecutive_failures
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| EMPTY_CELL.into()),
                last_run_cell(s.last_run_succeeded),
            ]);
        }
        out.push_str(&t.render());
        for s in &report.schedules {
            if let Some(problem) = &s.last_run_problem {
                out.push_str(&format!(
                    "  ! SnapshotSchedule {}/{}: last run failed: {}\n",
                    s.namespace, s.name, problem
                ));
            }
        }
    }

    render_maintenances(report, &mut out);

    // Rendered only when at least one exists: unlike the three core sections,
    // an optional-feature kind most installs never create earns no permanent
    // "(none)" line on the one-screen overview.
    if !report.snapshot_replications.is_empty() {
        out.push_str("\nSNAPSHOT REPLICATIONS\n");
        let mut t = Table::new(vec![
            "NAME",
            "NAMESPACE",
            "SOURCE",
            "DESTINATION",
            "PHASE",
            "SUSPENDED",
            "LAST-REPLICATED",
            "SELECTED",
            "COPIED",
            "PRESENT",
            "FAILED",
            "PRUNED",
        ]);
        for r in &report.snapshot_replications {
            let count = |v: Option<u32>| {
                v.map(|n| n.to_string())
                    .unwrap_or_else(|| EMPTY_CELL.into())
            };
            let run = r.last_run.unwrap_or_default();
            t.push(vec![
                r.name.clone(),
                r.namespace.clone(),
                r.source.clone(),
                r.destination.clone(),
                r.phase.clone(),
                r.suspended.to_string(),
                humanize_rfc3339(r.last_replicated.as_deref(), now),
                count(run.identities_selected),
                count(run.snapshots_copied),
                count(run.already_present),
                count(run.failed),
                count(run.pruned),
            ]);
        }
        out.push_str(&t.render());
        for r in &report.snapshot_replications {
            if let Some(problem) = &r.problem {
                out.push_str(&format!(
                    "  ! SnapshotReplication {}/{}: {}\n",
                    r.namespace, r.name, problem
                ));
            }
            // Neither fails the run, so the phase alone would hide them.
            let run = r.last_run.unwrap_or_default();
            for (n, what) in [
                (
                    run.damaged_copies,
                    "copies lack files that kopia could not read from the source",
                ),
                (
                    run.stale_copies_removed,
                    "copies were deleted from the destination by something other than Kopiur",
                ),
            ] {
                if let Some(n) = n.filter(|n| *n > 0) {
                    out.push_str(&format!(
                        "  ! SnapshotReplication {}/{}: {n} {what}\n",
                        r.namespace, r.name
                    ));
                }
            }
        }
    }

    out.push_str(&format!(
        "\nIN FLIGHT: {} snapshot(s), {} restore(s)\n",
        report.in_flight.snapshots, report.in_flight.restores
    ));
    if !report.stalled.is_empty() {
        out.push_str("\nSTALLED (won't progress without intervention):\n");
        for s in &report.stalled {
            out.push_str(&format!("  ! {} {}: {}\n", s.kind, s.object, s.message));
        }
    }
    if !report.notes.is_empty() {
        out.push_str("\nNOT SHOWN:\n");
        for n in &report.notes {
            out.push_str(&format!("  - {n}\n"));
        }
    }
    out
}

/// The MAINTENANCE section: each track's latest outcome and failure streak.
/// Rendered only when at least one `Maintenance` is listed, like the
/// replication section — a cluster that serves no such CRD gets no empty
/// section. Pure.
fn render_maintenances(report: &StatusReport, out: &mut String) {
    if report.maintenances.is_empty() {
        return;
    }
    out.push_str("\nMAINTENANCE\n");
    let mut t = Table::new(vec![
        "NAME",
        "NAMESPACE",
        "REPOSITORY",
        "QUICK",
        "FULL",
        "LAST-RUN",
    ]);
    let track = |outcome: Option<&str>, streak: Option<i64>| match (outcome, streak) {
        (None, _) => EMPTY_CELL.to_string(),
        (Some(o), None) => o.to_string(),
        (Some(o), Some(n)) => format!("{o} ({n} in a row)"),
    };
    for m in &report.maintenances {
        t.push(vec![
            m.name.clone(),
            m.namespace.clone(),
            m.repository.clone(),
            track(
                m.quick_last_outcome.as_deref(),
                m.quick_consecutive_failures,
            ),
            track(m.full_last_outcome.as_deref(), m.full_consecutive_failures),
            last_run_cell(m.last_run_succeeded),
        ]);
    }
    out.push_str(&t.render());
    for m in &report.maintenances {
        if let Some(problem) = &m.last_run_problem {
            out.push_str(&format!(
                "  ! Maintenance {}/{}: last run failed: {}\n",
                m.namespace, m.name, problem
            ));
        }
    }
}

/// `2026-06-11T03:00:12Z` → `9h ago`, for the relative columns.
fn humanize_rfc3339(ts: Option<&str>, now: DateTime<Utc>) -> String {
    ts.and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        .map(|t| format!("{} ago", human_age(t.with_timezone(&Utc), now)))
        .unwrap_or_else(|| EMPTY_CELL.into())
}

/// Run `status`: resolve the optional `--repository` filter, read the cluster,
/// join it into the report, then render for the requested format.
pub async fn run(
    ctx: &KubeCtx,
    args: &StatusArgs,
    output: OutputFormat,
    now: DateTime<Utc>,
) -> Result<String, CliError> {
    let repo_filter = match &args.repository {
        None => None,
        Some(name) => Some(
            resolve_repo_filter_for(
                ctx,
                name,
                args.repository_kind.into(),
                args.repository_namespace.as_deref(),
            )
            .await?,
        ),
    };
    let inputs = gather(ctx).await?;
    let report = build_report(&inputs, repo_filter.as_ref());
    match output {
        OutputFormat::Table | OutputFormat::Wide => Ok(render(&report, now)),
        OutputFormat::Yaml => structured(&report, Structured::Yaml, "status report"),
        OutputFormat::Json => structured(&report, Structured::Json, "status report"),
        // There is no single resource to name; the report is the output.
        OutputFormat::Name => Err(not_a_resource(
            "status report as -o name (status is a report, not a resource; use -o json)",
        )),
    }
}

#[cfg(test)]
mod tests;
