//! Which name a DIRECT restore's mover Job goes by (#887).
//!
//! The Job used to be named after the `Restore` itself, unbounded. It is now
//! [`crate::naming::restore_job_names`]'s bounded `current` name; a Restore of
//! 58 to 63 characters may still have an in-flight Job under its old name from
//! before the upgrade, and that Job is ADOPTED — tracked to terminal, retried
//! and deleted under its own name — never duplicated by a second mover writing
//! into the same target.

use super::*;

/// The name of this direct restore's mover Job: the legacy (pre-#887) name
/// when a Job by that name exists in `namespace`, else the bounded current
/// name. Resolved ONCE per pass and threaded into every create, observe, retry
/// and delete, so the four can never disagree. Costs a GET only for Restore
/// names of 58 to 63 characters (`legacy` is `None` otherwise).
pub(super) async fn direct_restore_job_name(
    ctx: &Context,
    namespace: &str,
    restore: &str,
) -> Result<String> {
    use k8s_openapi::api::batch::v1::Job;
    let (current, legacy) = crate::naming::restore_job_names(restore);
    if let Some(legacy) = legacy {
        let jobs: Api<Job> = Api::namespaced(ctx.client.clone(), namespace);
        if jobs.get_opt(&legacy).await?.is_some() {
            return Ok(legacy);
        }
    }
    Ok(current)
}
