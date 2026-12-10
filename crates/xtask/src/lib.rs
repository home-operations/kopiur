#![warn(missing_docs)]
#![doc = include_str!("../README.md")]

pub mod artifact;
pub mod crds;
pub mod dashboards;
pub mod docs;
pub mod file_length;
pub mod kopia_flags;
pub mod metric_lifetimes;
pub mod paths;
pub mod phases;
pub mod rbac;
pub mod scan;
pub mod ui_types;
pub mod wiring;
pub mod yaml;

use anyhow::Result;

use artifact::{Artifact, check_all, write_all};

/// Collect the artifacts a subcommand is responsible for.
pub fn collect(cmd: &str) -> Result<Vec<Artifact>> {
    Ok(match cmd {
        "gen-crds" => crds::artifacts()?,
        "gen-rbac" => rbac::artifacts()?,
        "gen-docs" => docs::artifacts()?,
        "gen-all" => {
            let mut v = crds::artifacts()?;
            v.extend(rbac::artifacts()?);
            v.extend(dashboards::artifacts()?);
            v.extend(docs::artifacts()?);
            v
        }
        other => anyhow::bail!("unknown command {other}"),
    })
}

/// Run an artifact-generating subcommand. Returns the process exit code to use.
///
/// `check-wiring` and `check-phases` are deliberately NOT routed here: they
/// produce no artifact and have no write mode, so they would have no meaning as
/// [`collect`] arms. Each has its own entry point, [`wiring::run`] and
/// [`phases::run`].
///
/// `gen-ui-types` IS routed here — it is a generated artifact and belongs to the
/// same drift gate — but it cannot be a [`collect`] arm either: `ts-rs` writes
/// its files itself instead of handing back content, and the tree it owns needs
/// a stale-file sweep the content-keyed [`Artifact`] machinery has no notion of.
/// It therefore runs beside the artifacts, and `gen-all` takes the worse of the
/// two exit codes so a TypeScript drift can never be masked by clean YAML.
///
/// `gen-kopia-flags` runs beside them for a different reason: it shells out to
/// the pinned kopia binary, and [`collect`]'s callers include the hermetic test
/// suite, which must not need one.
pub fn run(cmd: &str, check: bool) -> Result<i32> {
    match cmd {
        "gen-ui-types" => return ui_types::run(check),
        "gen-kopia-flags" => return kopia_flags::run(check),
        _ => {}
    }
    let code = run_artifacts(cmd, check)?;
    if cmd != "gen-all" {
        return Ok(code);
    }
    let code = code.max(ui_types::run(check)?);
    Ok(code.max(kopia_flags::run(check)?))
}

/// The [`Artifact`]-keyed half of [`run`]: generate in memory, then write or
/// compare against the checked-in files.
fn run_artifacts(cmd: &str, check: bool) -> Result<i32> {
    run_artifacts_with(
        cmd,
        &collect(cmd)?,
        check,
        &format!("run `cargo xtask {cmd}` and commit"),
    )
}

/// The one write-or-check flow over a generated artifact set: `--check`
/// compares and reports drift (with `drift_hint` saying how to fix it), the
/// default mode writes. `label` names the subcommand in the output — passed
/// explicitly so `gen-all`'s inner runs still print their own name.
pub fn run_artifacts_with(
    label: &str,
    artifacts: &[Artifact],
    check: bool,
    drift_hint: &str,
) -> Result<i32> {
    if check {
        if check_all(artifacts)? {
            println!("{label} --check: OK (no drift, {} files)", artifacts.len());
            Ok(0)
        } else {
            eprintln!("{label} --check: DRIFT detected — {drift_hint}");
            Ok(1)
        }
    } else {
        write_all(artifacts)?;
        println!("{label}: wrote {} files", artifacts.len());
        Ok(0)
    }
}
