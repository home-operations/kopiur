//! `Restore.spec.policy` — what a restore does when the repository is
//! unreachable or the snapshot is missing, and the resolved retry pacing.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How the restore reacts to a missing snapshot and how long it waits.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestorePolicy {
    /// What to do when the resolved source matches no snapshot (`Fail`/`Continue`).
    /// Absent means `Fail`, except for `source.fromPolicy`, where it means `Continue`
    /// unless the repository is a `kopiaServer`: a server hides snapshots the login may
    /// not see, so "none found" does not prove there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_missing_snapshot: Option<OnMissingSnapshot>,
    /// How long to wait for the source snapshot to appear before giving up (e.g. `5m`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_timeout: Option<String>,
    /// What to do when the mover cannot reach the repository (`Retry`/`Fail`).
    /// Absent means `Retry`: the restore goes back to `Pending` and runs again
    /// once the repository is `Ready`. `Fail` makes such a failure final.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_repository_unavailable: Option<OnRepositoryUnavailable>,
    /// Limits and pacing for `onRepositoryUnavailable: Retry`. Absent means
    /// no attempt cap, no time limit, and a 30s backoff doubling to 10m.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_retry: Option<RepositoryRetry>,
}

/// Default first delay before a restore is retried after a repository outage.
pub const DEFAULT_REPOSITORY_RETRY_INITIAL: std::time::Duration =
    std::time::Duration::from_secs(30);
/// Default ceiling for the delay between repository-outage retries.
pub const DEFAULT_REPOSITORY_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(600);

/// What to do when a restore's mover cannot reach the repository. Defaults to
/// `Retry`, so an outage never leaves a restore-on-create PVC stuck `Pending`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum OnRepositoryUnavailable {
    /// Go back to `Pending` and run again once the repository is `Ready`.
    #[default]
    Retry,
    /// Treat the failure as final.
    Fail,
}

/// Limits and pacing for retrying a restore after a repository outage.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryRetry {
    /// Give up after this many failed attempts. Absent means no cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_attempts: Option<u32>,
    /// Give up once this long has passed since the first failure (e.g. `6h`).
    /// Absent means no time limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<String>,
    /// Delay between attempts. Absent means `30s` doubling up to `10m`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backoff: Option<RetryBackoff>,
}

/// The delay between repository-outage retries: it starts at `initial` and
/// doubles after each failed attempt, up to `max`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetryBackoff {
    /// Delay before the first retry (e.g. `30s`, the default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial: Option<String>,
    /// Longest delay between retries (e.g. `10m`, the default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<String>,
}

/// `policy.onRepositoryUnavailable` + `policy.repositoryRetry` resolved to what
/// a reconciler acts on, with every default applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepositoryOutagePolicy {
    /// Retry after a repository outage, within these limits.
    Retry(ResolvedRepositoryRetry),
    /// A repository outage fails the restore for good.
    Fail,
}

/// [`RepositoryRetry`] with its defaults applied and its durations parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedRepositoryRetry {
    /// Attempt cap; `None` means no cap.
    pub max_attempts: Option<u32>,
    /// Time limit measured from the first failure; `None` means no limit.
    pub within: Option<std::time::Duration>,
    /// Delay before the first retry.
    pub initial: std::time::Duration,
    /// Longest delay between retries (never below `initial`).
    pub max: std::time::Duration,
}

impl Default for ResolvedRepositoryRetry {
    fn default() -> Self {
        Self {
            max_attempts: None,
            within: None,
            initial: DEFAULT_REPOSITORY_RETRY_INITIAL,
            max: DEFAULT_REPOSITORY_RETRY_MAX,
        }
    }
}

impl RestorePolicy {
    /// Resolve the repository-outage policy. Unparseable or zero durations fall
    /// back to the defaults; the webhook rejects them at admission, so this is
    /// only a defensive path for an object admitted without the webhook.
    pub fn repository_outage(&self) -> RepositoryOutagePolicy {
        match self.on_repository_unavailable.unwrap_or_default() {
            OnRepositoryUnavailable::Fail => RepositoryOutagePolicy::Fail,
            OnRepositoryUnavailable::Retry => {
                let positive = |s: Option<&str>| {
                    s.and_then(crate::duration::parse_go_duration)
                        .filter(|d| !d.is_zero())
                };
                let retry = self.repository_retry.as_ref();
                let backoff = retry.and_then(|r| r.backoff.as_ref());
                let initial = positive(backoff.and_then(|b| b.initial.as_deref()))
                    .unwrap_or(DEFAULT_REPOSITORY_RETRY_INITIAL);
                let max = positive(backoff.and_then(|b| b.max.as_deref()))
                    .unwrap_or(DEFAULT_REPOSITORY_RETRY_MAX)
                    .max(initial);
                RepositoryOutagePolicy::Retry(ResolvedRepositoryRetry {
                    max_attempts: retry.and_then(|r| r.max_attempts).filter(|n| *n > 0),
                    within: positive(retry.and_then(|r| r.within.as_deref())),
                    initial,
                    max,
                })
            }
        }
    }
}

/// The repository-outage policy of a spec whose `policy` may be absent.
pub fn repository_outage_policy(policy: Option<&RestorePolicy>) -> RepositoryOutagePolicy {
    match policy {
        Some(p) => p.repository_outage(),
        None => RepositoryOutagePolicy::Retry(ResolvedRepositoryRetry::default()),
    }
}

/// What to do when the resolved source matches no snapshot. Defaults to `Fail`
/// (fail-closed) so an explicit restore can never silently no-op; choose
/// `Continue` to provision an empty volume instead (deploy-or-restore).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum OnMissingSnapshot {
    /// Fail-closed; the default for explicit `snapshotRef`/`identity` sources.
    #[default]
    Fail,
    /// Proceed with an empty volume (deploy-or-restore); the default for `fromPolicy`.
    Continue,
}
