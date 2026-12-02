//! `kubectl kopiur suspend|resume <kind> <name>` — toggle the declarative
//! suspend field (ADR-0005 §14(e)) on any kind that has one.
//!
//! The kind routing and the patch live in [`kopiur_ops::suspend`]; this module
//! renders the resulting report for the requested `-o` format.

use kopiur_ops::suspend::SuspendReport;

use crate::cli::SuspendArgs;
use crate::context::KubeCtx;
use crate::error::CliError;
use crate::output::{OutputFormat, Structured, structured};

/// Render the report for the requested output format. Pure.
pub fn render(report: &SuspendReport, output: OutputFormat) -> Result<String, CliError> {
    let resource = format!(
        "{}.{}/{}",
        report.meta.singular,
        kopiur_api::GROUP,
        report.name
    );
    match output {
        OutputFormat::Table | OutputFormat::Wide => {
            let verb = if report.desired {
                "suspended"
            } else {
                "resumed"
            };
            if report.previous == report.desired {
                Ok(format!("{resource} unchanged (already {verb})\n"))
            } else {
                Ok(format!("{resource} {verb}\n"))
            }
        }
        OutputFormat::Yaml => structured(&report.object, Structured::Yaml, "patched object"),
        OutputFormat::Json => structured(&report.object, Structured::Json, "patched object"),
        OutputFormat::Name => Ok(format!("{resource}\n")),
    }
}

/// Entry point for both `suspend` (desired=true) and `resume` (desired=false).
pub async fn run(
    ctx: &KubeCtx,
    args: &SuspendArgs,
    desired: bool,
    output: OutputFormat,
) -> Result<String, CliError> {
    if matches!(ctx.scope, crate::context::Scope::All) {
        return Err(CliError::AllNamespacesNotApplicable {
            command: if desired { "suspend" } else { "resume" },
        });
    }
    let report = kopiur_ops::suspend::set_suspended(
        ctx,
        args.kind.into(),
        Some(ctx.namespace.as_str()),
        &args.name,
        desired,
    )
    .await?;
    render(&report, output)
}

#[cfg(test)]
mod tests;
