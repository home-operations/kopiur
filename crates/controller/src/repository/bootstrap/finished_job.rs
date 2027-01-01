//! Reading a finished bootstrap Job into the status.

use k8s_openapi::api::batch::v1::Job;
use kopiur_api::repository::ServerConnectInputs;
use kube::runtime::controller::Action;

use super::BootstrapScope;
use super::finalize::finalize_bootstrap;
use crate::error::Result;
use crate::health;
use crate::io;
use crate::repository::shared::RepoObject;

/// [`finalize_bootstrap`] for `job`, with what has to be read off the Job itself. `None`
/// while its result is not there yet.
pub(crate) async fn read_finished_job<R: RepoObject>(
    s: BootstrapScope<'_, R>,
    job_name: &str,
    job: &Job,
    terminal: io::MoverJobTerminal,
    probe_run: bool,
    seed_armed: bool,
    attempted: Option<&ServerConnectInputs>,
) -> Result<Option<Action>> {
    // The deadline the Job actually ran with (exact even under
    // deadline escalation), for the deadline-kill classification's
    // condition message (#414).
    let job_deadline_secs = job
        .spec
        .as_ref()
        .and_then(|s| s.active_deadline_seconds)
        .unwrap_or_else(|| {
            health::bootstrap_deadline_seconds(
                s.repo
                    .spec_bootstrap()
                    .and_then(|b| b.failure_policy.as_ref())
                    .and_then(|fp| fp.active_deadline_seconds),
            )
        });
    // The Job's own completion time is when its index-blob count
    // was observed; fall back to now only if the apiserver recorded
    // none (#458).
    let index_blob_observed_at = job
        .status
        .as_ref()
        .and_then(|s| s.completion_time.as_ref())
        .map(|t| t.0.to_string())
        .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
    finalize_bootstrap(
        s,
        job_name,
        terminal,
        job_deadline_secs,
        probe_run,
        seed_armed,
        &index_blob_observed_at,
        io::bootstrap_job_credential_version(job.metadata.annotations.as_ref()),
        attempted,
    )
    .await
}
