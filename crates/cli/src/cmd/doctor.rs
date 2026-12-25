//! `kubectl kopiur doctor` — diagnose an installation: CRDs, operator and
//! webhook health (including a live admission probe), repository readiness,
//! credential Secrets, blocked/stuck work, recent failures, and recent
//! warnings.
//!
//! The checks themselves live in [`kopiur_ops::doctor`] (shared with the web
//! UI); this module is the command surface: flags → [`DoctorParams`], then the
//! report rendered as text/JSON/YAML with the exit code it implies.

use chrono::{DateTime, Utc};
use kopiur_ops::doctor::{
    CheckResult, Denial, DoctorParams, DoctorReport, FindingSeverity, Outcome, SUMMARY_CAP,
    Severity, doctor_scope, run_all,
};

use crate::cli::DoctorArgs;
use crate::context::{KubeCtx, Scope};
use crate::error::CliError;
use crate::output::{OutputFormat, Structured, not_a_resource, structured};

/// The word the text report prints for one severity. Exhaustive over the
/// shared [`Severity`] the console's lamp also reads, so the two surfaces
/// cannot colour the same check differently (#695).
pub fn severity_word(severity: Severity) -> &'static str {
    match severity {
        Severity::Pass => "ok",
        Severity::NotPermitted => "skip",
        Severity::Warn => "warn",
        Severity::Fail => "FAIL",
    }
}

/// `denied` as one clause, in [`Denial`]'s own words.
fn joined(denied: &[Denial], words: fn(&Denial) -> String) -> String {
    denied.iter().map(words).collect::<Vec<_>>().join("; ")
}

/// How much of each check's findings the text report prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    /// The check's own capped sentence, and where to find the rest.
    Summary,
    /// Every object the check found, one line each (`-o wide`).
    EveryObject,
}

/// The lines naming the objects behind a warning or failure. The sentence above
/// them is capped, so [`Detail::Summary`] says how to list them all. Pure.
fn render_objects(result: &CheckResult, detail: Detail) -> String {
    let count = result.objects.len() + result.other_objects.len();
    match detail {
        Detail::Summary if count > SUMMARY_CAP => {
            format!("        objects: {count}; list them all with `-o wide`\n")
        }
        Detail::Summary => String::new(),
        Detail::EveryObject => {
            let known = result
                .objects
                .iter()
                .map(|o| object_line(o.severity, &o.label(), &o.message, o.fix.as_deref()));
            let other = result
                .other_objects
                .iter()
                .map(|o| object_line(o.severity, &o.label(), &o.message, None));
            known.chain(other).collect()
        }
    }
}

/// One object of [`Detail::EveryObject`], with its own fix beneath it when the
/// check knows one. Pure.
fn object_line(severity: FindingSeverity, label: &str, message: &str, fix: Option<&str>) -> String {
    let level = match severity {
        FindingSeverity::Fail => severity_word(Severity::Fail),
        FindingSeverity::Warn => severity_word(Severity::Warn),
    };
    let fix = fix
        .map(|fix| format!("          fix: {fix}\n"))
        .unwrap_or_default();
    format!("        - {level} {label}: {message}\n{fix}")
}

/// Render one check: its line, then any continuation lines. Pure.
fn render_check(result: &CheckResult, detail: Detail) -> String {
    let word = severity_word(result.outcome.severity());
    let title = result.check.title();
    let mut out = match &result.outcome {
        Outcome::Pass => match &result.note {
            Some(note) => format!("  {word:<5} {title}: {note}\n"),
            None => format!("  {word:<5} {title}\n"),
        },
        Outcome::Warn(msg) => format!("  {word:<5} {title}: {msg}\n"),
        Outcome::NotPermitted(denied) => format!(
            "  {word:<5} {title}: {}\n        fix: {}\n",
            joined(denied, Denial::sentence),
            joined(denied, Denial::fix)
        ),
        Outcome::Fail { what, why, fix } => {
            format!("  {word:<5} {title}: {what}\n        why: {why}\n        fix: {fix}\n")
        }
    };
    // A warning or failure that also could not read something says so beneath
    // its own finding. A pass with a denial has said it in its note.
    match &result.outcome {
        Outcome::Warn(_) | Outcome::Fail { .. } if !result.denied.is_empty() => {
            out.push_str(&format!(
                "        not checked: {}\n        fix: {}\n",
                joined(&result.denied, Denial::sentence),
                joined(&result.denied, Denial::fix)
            ));
        }
        Outcome::Pass | Outcome::Warn(_) | Outcome::NotPermitted(_) | Outcome::Fail { .. } => {}
    }
    // A pass prints its note on its own line above; anything else adds it
    // beneath (a not-permitted credentials check names the Secret here).
    match (&result.outcome, &result.note) {
        (Outcome::Warn(_) | Outcome::NotPermitted(_) | Outcome::Fail { .. }, Some(note)) => {
            out.push_str(&format!("        note: {note}\n"));
        }
        (Outcome::Pass, Some(_))
        | (
            Outcome::Pass | Outcome::Warn(_) | Outcome::NotPermitted(_) | Outcome::Fail { .. },
            None,
        ) => {}
    }
    out.push_str(&render_objects(result, detail));
    out
}

/// How the summary line names what the run read.
fn scope_phrase(scope: &Scope) -> String {
    match scope {
        Scope::All => "every namespace".to_string(),
        Scope::Namespace(ns) => format!("namespace {ns}"),
    }
}

/// Render the human report. Pure.
pub fn render(report: &DoctorReport, scope: &Scope, detail: Detail) -> String {
    let mut out = String::new();
    for result in &report.checks {
        out.push_str(&render_check(result, detail));
    }
    let count = |severity: Severity| {
        report
            .checks
            .iter()
            .filter(|c| c.outcome.severity() == severity)
            .count()
    };
    out.push_str(&format!(
        "\n{} check(s): {} failed, {} warning(s), {} not permitted (scope: {})\n",
        report.checks.len(),
        count(Severity::Fail),
        count(Severity::Warn),
        count(Severity::NotPermitted),
        scope_phrase(scope)
    ));
    out
}

/// The context one doctor run reads through: the caller's, with its scope
/// replaced by [`doctor_scope`] of the namespace the user explicitly passed.
///
/// Doctor diagnoses the installation, so without `-n` it reads every namespace
/// — the kubeconfig context's namespace is NOT a request to narrow it (that
/// default is what made `kubectl kopiur doctor` report `ok` for failures the
/// console showed, #695). The context's own `namespace` is left alone: the
/// admission probe dry-runs into it.
pub fn doctor_ctx(ctx: &KubeCtx, explicit_namespace: Option<&str>) -> KubeCtx {
    let mut ctx = ctx.clone();
    ctx.scope = doctor_scope(explicit_namespace);
    ctx
}

/// Run all checks in order.
pub async fn run(
    ctx: &KubeCtx,
    explicit_namespace: Option<&str>,
    args: &DoctorArgs,
    output: OutputFormat,
    now: DateTime<Utc>,
) -> Result<crate::CmdOutput, CliError> {
    let params = DoctorParams {
        stuck_threshold: args.stuck_threshold,
        failure_lookback: args.failure_lookback,
        // The CLI does not know where the operator runs; doctor finds its
        // Deployments by the chart's component labels across all namespaces.
        operator_namespace: None,
        // `kubectl kopiur doctor` diagnoses the whole installation, so it runs
        // every check. The subset exists for a caller that has one question and
        // pays for the answer on every page view — see `DoctorParams::checks`.
        checks: None,
        // This user can already read the same Events with `kubectl`.
        event_text: str::to_string,
    };
    let ctx = doctor_ctx(ctx, explicit_namespace);
    let report = run_all(&ctx, &params, now).await;
    let exit = report.exit_code();
    let text = match output {
        OutputFormat::Table => render(&report, &ctx.scope, Detail::Summary),
        OutputFormat::Wide => render(&report, &ctx.scope, Detail::EveryObject),
        OutputFormat::Yaml => structured(&report, Structured::Yaml, "doctor report")?,
        OutputFormat::Json => structured(&report, Structured::Json, "doctor report")?,
        OutputFormat::Name => {
            return Err(not_a_resource(
                "doctor report as -o name (doctor is a report, not a resource; use -o json)",
            ));
        }
    };
    Ok(crate::CmdOutput { text, exit })
}

#[cfg(test)]
mod tests;
