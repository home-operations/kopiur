//! Parking a repository the operator must leave exactly as it is.
//!
//! A repository whose spec does not say how to reach it, or that contradicts what it
//! was set up against, gets a condition and nothing else: no connect, no create, no
//! change to its `Maintenance`, and no released finalizer. Both reconcilers call
//! [`park_verdict`] before any of those steps.

use std::time::Duration;

use kopiur_api::error::ValidationError;
use kopiur_api::repository::AnyRepository;
use kopiur_api::validate;
use kube::Api;
use kube::ResourceExt;
use kube::runtime::controller::Action;

use super::shared::RepoObject;
use crate::consts::{FIX_REPOSITORY_ACCESS_ACTION, REPOSITORY_ACCESS_INVALID_REASON};
use crate::context::Context;
use crate::error::Result;
use crate::io;

/// How long a parked repository waits. An edit of the object wakes it at once.
const PARKED_REQUEUE: Duration = Duration::from_secs(300);

/// Why a repository is parked: the spec, or its pin, does not say which repository this
/// is or how to open it. Never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Park(Vec<ValidationError>);

impl Park {
    fn message(&self) -> String {
        let errs: Vec<String> = self.0.iter().map(ToString::to_string).collect();
        errs.join("; ")
    }
}

/// **Pure.** Why `repo` must be parked, or `None` for one that may be used.
pub(crate) fn park_verdict(repo: AnyRepository<'_>) -> Option<Park> {
    let errs = validate::validate_repository_access(repo);
    if !errs.is_empty() {
        return Some(Park(errs));
    }
    repo.route().err().map(|e| Park(vec![e.into()]))
}

/// Report `park` on the repository's conditions, and as a Warning Event when it
/// is news. The phase and every other status field stay as they are.
pub(crate) async fn park<R: RepoObject>(
    ctx: &Context,
    repo: &R,
    api: &Api<R>,
    park: &Park,
) -> Result<Action> {
    let (reason, message) = (REPOSITORY_ACCESS_INVALID_REASON, park.message());
    let existing = repo.conditions();
    let generation = repo.meta().generation;
    let conditions = io::set_ready(
        &existing,
        generation,
        io::ReadyOutcome::Stalled,
        reason,
        &message,
    );
    let news = conditions != existing;
    io::patch_status_if_changed(
        api,
        &repo.name_any(),
        repo.status_json().as_ref(),
        serde_json::json!({ "observedGeneration": generation, "conditions": conditions }),
    )
    .await?;
    if news {
        io::publish_warning_event(ctx, repo, reason, FIX_REPOSITORY_ACCESS_ACTION, &message).await;
    }
    Ok(Action::requeue(PARKED_REQUEUE))
}

#[cfg(test)]
mod tests;
