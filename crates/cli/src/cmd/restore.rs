//! `kubectl kopiur restore` — the one-liner over the `Restore` CRD: exactly
//! one source (snapshot / policy / raw identity) into exactly one target
//! (created PVC / existing PVC / populator), with optional wait + log stream.
//!
//! `target.streamExec` (#451) is deliberately NOT here: piping one virtual file
//! into a command in a running Pod needs a selector, a container and an argv,
//! which is a manifest shape rather than a flag set. It is refused by name.
//!
//! The CR-building and terminal-phase classification live in
//! [`kopiur_ops::actions::restore`], shared with the web UI; the clap flags are
//! mapped onto its `RestoreRequest` by the conversion in [`crate::cli`]. What
//! stays here is the CLI's own surface: the `--wait`/`--logs` loop and the
//! rendering.

use chrono::{DateTime, Utc};
use kopiur_api::Restore;
use kopiur_ops::OpsError;
use kopiur_ops::actions::restore::{
    RestoreRequest, build_restore, create_restore, failure_detail, success_summary, terminal,
};
use kube::api::Api;

use crate::CmdOutput;
use crate::cli::RestoreArgs;
use crate::context::KubeCtx;
use crate::error::CliError;
use crate::output::OutputFormat;
use crate::wait::{DEFAULT_WAIT_TIMEOUT, wait_for};

/// Run `restore`.
pub async fn run(
    ctx: &KubeCtx,
    args: &RestoreArgs,
    output: OutputFormat,
    now: DateTime<Utc>,
) -> Result<CmdOutput, CliError> {
    if matches!(ctx.scope, crate::context::Scope::All) {
        return Err(CliError::AllNamespacesNotApplicable { command: "restore" });
    }
    let ns = ctx.namespace.as_str();
    let restores: Api<Restore> = Api::namespaced(ctx.client.clone(), ns);
    // clap's `source`/`target` ArgGroups already refused every other shape; the
    // conversion still refuses by name rather than panicking (see `crate::cli`).
    let req = RestoreRequest::try_from(args)?;
    let restore = build_restore(&req, ns, now);
    let name = restore.metadata.name.clone().expect("name set by builder");
    let created = create_restore(ctx, ns, restore).await?;

    let wait = args.wait || args.logs;
    let created_line = format!("restore.{}/{} created\n", kopiur_api::GROUP, name);
    if !wait {
        let text = match output {
            OutputFormat::Table | OutputFormat::Wide => created_line,
            OutputFormat::Yaml => {
                // Through a JSON Value first, so the externally-tagged enums
                // (source/target) are emitted in the cluster's plain-mapping
                // encoding whatever the YAML emitter's enum style (convention #5).
                let value = serde_json::to_value(&created).map_err(|e| {
                    CliError::Ops(OpsError::Serialization {
                        what: "created Restore",
                        source: e.into(),
                    })
                })?;
                crate::output::to_yaml(&value).map_err(|e| {
                    CliError::Ops(OpsError::Serialization {
                        what: "created Restore",
                        source: e.into(),
                    })
                })?
            }
            OutputFormat::Json => {
                let mut s = serde_json::to_string_pretty(&created).map_err(|e| {
                    CliError::Ops(OpsError::Serialization {
                        what: "created Restore",
                        source: e.into(),
                    })
                })?;
                s.push('\n');
                s
            }
            OutputFormat::Name => format!("restore.{}/{}\n", kopiur_api::GROUP, name),
        };
        return Ok(CmdOutput { text, exit: 0 });
    }

    eprint!("{created_line}");
    let log_task = if args.logs {
        let ctx_clone = ctx.clone();
        let restore_name = name.clone();
        Some(tokio::spawn(async move {
            crate::cmd::logs::stream_target_logs_when_ready(
                &ctx_clone,
                crate::cmd::logs::LogsTarget::Restore,
                &restore_name,
            )
            .await
        }))
    } else {
        None
    };

    let timeout = args.timeout.unwrap_or(DEFAULT_WAIT_TIMEOUT);
    let verdict = wait_for(
        &restores,
        &name,
        format!("restore {name}"),
        format!(
            "follow it with `kubectl kopiur logs restore {name} -n {ns} -f`, or raise --timeout"
        ),
        timeout,
        terminal,
    )
    .await;

    if let Some(mut task) = log_task
        && tokio::time::timeout(std::time::Duration::from_secs(5), &mut task)
            .await
            .is_err()
    {
        task.abort();
    }

    match verdict? {
        Ok(completed) => Ok(CmdOutput {
            text: success_summary(&completed),
            exit: 0,
        }),
        Err(failed) => {
            eprint!("{}", failure_detail(&failed));
            Ok(CmdOutput {
                text: String::new(),
                exit: 1,
            })
        }
    }
}

#[cfg(test)]
mod tests;
