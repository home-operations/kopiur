//! The parts of startup that are decisions rather than IO.
//!
//! `main` is a binary crate, so anything that lives there is untestable by
//! construction — and two of the things that lived there are the readiness state
//! machine and the list of resources the UI must be allowed to impersonate,
//! which are exactly the parts where being wrong is silent. A wrong
//! `userextras/<key>` fan-out fails every request from a proxy that asserts
//! extras; a readiness machine that stops following its channel leaves `/readyz`
//! answering `ok` over a frozen cache.
//!
//! So they live here instead. What stays in `main` is the IO around them: build
//! the client, spawn the tasks, hand the results to these functions.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use tokio::sync::watch;

use crate::auth::identity::SYSTEM_AUTHENTICATED;
use crate::cache::stores::CacheHealth;
use crate::config::{AuthConfig, AuthMode, CACHE_SYNC_TIMEOUT, UiConfig};
use crate::ops_listener::{CacheState, Readiness};

/// API group of `users` and `groups`. The empty string is the core group.
pub const CORE_GROUP: &str = "";

/// API group of `userextras/<key>` — which is NOT the core group.
///
/// This line used to be a comment on [`CORE_GROUP`] claiming all three
/// impersonation resources lived there, and the startup check believed it, so a
/// deployment with `impersonateExtraKeys` asked about `userextras/<key>` in the
/// core group while the role granted it in this one. The review came back
/// denied and the pod never became ready — the same symptom as the
/// `resourceNames` mismatch, from an unrelated cause, and latent until someone
/// configured an extra key.
pub const AUTHENTICATION_GROUP: &str = "authentication.k8s.io";

/// The two resources the UI must be able to `impersonate` for anything at all to
/// work. Configured `userextras/<key>` subjects are checked alongside them.
pub const IMPERSONATION_RESOURCES: [&str; 2] = ["users", "groups"];

/// One `impersonate` permission this deployment needs, phrased the way the
/// apiserver will be asked about it.
///
/// The `name` is the load-bearing part. An RBAC rule carrying
/// `resourceNames: ["kopiur-console"]` authorizes `impersonate users/kopiur-console`
/// and NOTHING ELSE — in particular it does not authorize the *unnamed* question
/// "may I impersonate users?", which is what a `SelfSubjectAccessReview` asks
/// when its `ResourceAttributes` carry no name. So a startup check that always
/// asked the unnamed question was denied by exactly the narrow grant the chart
/// ships for anonymous mode, and the pod never became ready: the grant and the
/// check were each right on their own and never met.
///
/// Carrying the name here makes the check ask for the permission the deployment
/// will actually exercise, so the two cannot drift apart again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImpersonationTarget {
    /// API group the resource lives in: [`CORE_GROUP`] for `users` and `groups`,
    /// [`AUTHENTICATION_GROUP`] for `userextras/<key>`.
    pub api_group: String,
    /// `users`, `groups`, or `userextras/<key>`.
    pub resource: String,
    /// The single principal this deployment can impersonate for `resource`, when
    /// that set is closed and known at startup. `None` means the deployment may
    /// impersonate arbitrary names, which is also how the RBAC is written, so
    /// the unnamed question is the right one to ask.
    pub name: Option<String>,
}

impl ImpersonationTarget {
    /// A core-group target whose RBAC grant is not name-scoped.
    fn any(resource: impl Into<String>) -> Self {
        Self {
            api_group: CORE_GROUP.to_string(),
            resource: resource.into(),
            name: None,
        }
    }

    /// A core-group target pinned to one principal, mirroring `resourceNames`.
    fn named(resource: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            api_group: CORE_GROUP.to_string(),
            resource: resource.into(),
            name: Some(name.into()),
        }
    }

    /// A `userextras/<key>` target, which lives in a different API group and is
    /// never name-scoped — Kubernetes RBAC has no `userextras/*`, so the chart
    /// emits one unscoped rule per key.
    fn extra(key: &str) -> Self {
        Self {
            api_group: AUTHENTICATION_GROUP.to_string(),
            resource: format!("userextras/{key}"),
            name: None,
        }
    }
}

impl fmt::Display for ImpersonationTarget {
    /// `users/kopiur-console`, bare `users`, or
    /// `authentication.k8s.io/userextras/scopes` — the group is shown only when
    /// it is not the core one, because that is precisely the detail that was
    /// wrong and an operator reading the error needs it to write the rule.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.api_group.is_empty() {
            write!(f, "{}/", self.api_group)?;
        }
        match &self.name {
            Some(name) => write!(f, "{}/{name}", self.resource),
            None => f.write_str(&self.resource),
        }
    }
}

/// Every impersonation permission the UI must hold for this configuration.
///
/// `users` and `groups` always; plus `userextras/<key>` for each configured
/// extra key, because a proxy that asserts an extra the UI may not impersonate
/// fails every request — and fails with a message pointing at the wrong thing.
///
/// Each target is name-scoped exactly when the chart's rule for it is, so the
/// question asked matches the grant given:
///
/// | mode | `users` | `groups` |
/// |---|---|---|
/// | anonymous-only | the anonymous user | its groups + `system:authenticated` |
/// | header, `allowedGroups` set | any | the allowlist + `system:authenticated` |
/// | header, no allowlist | any | any |
///
/// `userextras/<key>` is never name-scoped: the chart emits one unscoped rule
/// per key, because Kubernetes RBAC has no `userextras/*`.
#[must_use]
pub fn impersonation_targets(cfg: &UiConfig) -> Vec<ImpersonationTarget> {
    let mut targets = vec![user_target(&cfg.auth.mode)];
    targets.extend(group_targets(&cfg.auth));
    targets.extend(
        cfg.auth
            .extra_keys
            .iter()
            .map(|key| ImpersonationTarget::extra(key)),
    );
    targets
}

/// The `users` permission: one fixed name in anonymous-only mode, any name when
/// a proxy asserts whoever authenticated.
fn user_target(mode: &AuthMode) -> ImpersonationTarget {
    match mode {
        AuthMode::AnonymousOnly(anonymous) => {
            ImpersonationTarget::named(USERS_RESOURCE, &anonymous.user)
        }
        // Header mode covers the `anonymous_fallback` case too: a fallback does
        // not close the set, because the header can still assert anyone.
        AuthMode::Headers { .. } => ImpersonationTarget::any(USERS_RESOURCE),
    }
}

/// The `groups` permissions, one per name whenever the impersonatable set is
/// closed.
///
/// `system:authenticated` is appended to every identity by
/// `auth::identity::finish`, and it is never filtered by the allowlist, so it
/// belongs in every closed set here — a check that omitted it would pass while
/// the first real request was refused for the one group the console always
/// sends.
fn group_targets(auth: &AuthConfig) -> Vec<ImpersonationTarget> {
    let closed: BTreeSet<&str> = match (&auth.mode, &auth.allowed_groups) {
        (AuthMode::AnonymousOnly(anonymous), _) => {
            anonymous.groups.iter().map(String::as_str).collect()
        }
        (AuthMode::Headers { .. }, Some(allowed)) => allowed.iter().map(String::as_str).collect(),
        // Nothing closes the set, and the RBAC rule is unscoped to match.
        (AuthMode::Headers { .. }, None) => {
            return vec![ImpersonationTarget::any(GROUPS_RESOURCE)];
        }
    };

    closed
        .into_iter()
        .chain(std::iter::once(SYSTEM_AUTHENTICATED))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|group| ImpersonationTarget::named(GROUPS_RESOURCE, group))
        .collect()
}

/// `IMPERSONATION_RESOURCES[0]`, named so the two constructors below read.
const USERS_RESOURCE: &str = IMPERSONATION_RESOURCES[0];

/// `IMPERSONATION_RESOURCES[1]`.
const GROUPS_RESOURCE: &str = IMPERSONATION_RESOURCES[1];

/// What one [`CacheHealth`] means for `/readyz`.
///
/// The single translation point between what the stores know and what a probe
/// reports, exhaustive so a new health cannot reach a kubelet without someone
/// deciding what it is called. [`CacheState::Disabled`] and
/// [`CacheState::SyncTimedOut`] are deliberately not producible here: the stores
/// have no idea whether they were configured at all, and the sync budget is
/// startup's rule, not theirs.
#[must_use]
pub fn cache_state(health: CacheHealth) -> CacheState {
    match health {
        CacheHealth::Syncing => CacheState::Syncing,
        CacheHealth::Synced => CacheState::Synced,
        CacheHealth::WatchEnded { .. } => CacheState::WatchEnded,
    }
}

/// Follow the cache's health channel for the process's life, keeping `/readyz`
/// telling the truth about it.
///
/// Never returns while the supervisor lives. That is the whole point: readiness
/// has to be able to *degrade*, so a task that stopped watching once the cache
/// went green would be the bug rather than the optimisation. It also has to be
/// able to recover — a sync that lands after the budget makes the pod ready
/// without a restart.
///
/// Awaiting the channel rather than `Store::wait_until_ready` is load-bearing:
/// kube delivers per-store readiness through a `oneshot` that holds exactly one
/// waker, so a second waiter on a still-cold store can be lost forever. The
/// single join lives in [`crate::cache::stores`]; everyone else reads this
/// channel.
pub async fn track_cache_readiness(
    mut health_rx: watch::Receiver<CacheHealth>,
    readiness: Arc<Readiness>,
) {
    let initial = initial_cache_state(&mut health_rx).await;
    readiness.set_cache(initial);
    if let CacheState::SyncTimedOut = initial {
        report_sync_timeout();
    }

    while health_rx.changed().await.is_ok() {
        let state = cache_state(*health_rx.borrow_and_update());
        readiness.set_cache(state);
        report_cache_state(state);
    }

    // The supervisor task itself ended, so nothing will ever update this again.
    // Whatever the cache was, it is now unattended.
    readiness.set_cache(CacheState::WatchEnded);
    tracing::error!(
        "the kopiur-ui cache stopped, so /readyz reports cache-watch-ended; restart the pod"
    );
}

/// What the first [`CACHE_SYNC_TIMEOUT`] of watching produced.
///
/// Never [`CacheState::Syncing`]: the point of the budget is that "still
/// waiting" stops being an acceptable answer once it has been exceeded.
pub async fn initial_cache_state(health_rx: &mut watch::Receiver<CacheHealth>) -> CacheState {
    tokio::time::timeout(CACHE_SYNC_TIMEOUT, settled(health_rx))
        .await
        .unwrap_or(CacheState::SyncTimedOut)
}

/// Resolve as soon as the cache's health is something other than
/// [`CacheHealth::Syncing`], or the channel closes.
///
/// `borrow_and_update` before each wait, so a value published before this was
/// called (a store set that synced while the task was still being spawned) is
/// seen rather than waited past.
pub async fn settled(health_rx: &mut watch::Receiver<CacheHealth>) -> CacheState {
    loop {
        match *health_rx.borrow_and_update() {
            CacheHealth::Syncing => {}
            CacheHealth::Synced => return CacheState::Synced,
            CacheHealth::WatchEnded { .. } => return CacheState::WatchEnded,
        }
        if health_rx.changed().await.is_err() {
            // Every sender is gone, so `Syncing` can never become anything else.
            return CacheState::WatchEnded;
        }
    }
}

/// Say what a change of cache state means, at the level it deserves.
///
/// Exhaustive: a state nobody chose a log line for is a state that changes
/// `/readyz` silently. The two that stop the pod serving get their own
/// remediation; the rest share one line, because the state token is what an
/// operator greps for and `/readyz` reports it either way.
fn report_cache_state(state: CacheState) {
    match state {
        // Ready again, still filling, or never configured. `Disabled` is set by
        // `main` before anything can publish, so it is not a transition this
        // task can actually observe.
        CacheState::Synced | CacheState::Syncing | CacheState::Disabled => {
            tracing::info!(?state, "the kopiur-ui cache state changed");
        }
        CacheState::SyncTimedOut => report_sync_timeout(),
        CacheState::WatchEnded => {
            tracing::error!("a kopiur-ui cache watch ended and will not recover; restart the pod")
        }
    }
}

/// The one message an operator gets when the stores never finished listing.
fn report_sync_timeout() {
    tracing::error!(
        budget_secs = CACHE_SYNC_TIMEOUT.as_secs(),
        "the kopiur-ui cache has not finished its initial list, so /readyz reports \
         cache-sync-timed-out. Check that the kopiur CRDs are installed and the chart's \
         ui.rbac grants list/watch, or set KOPIUR_UI_CACHE=false. Still watching."
    );
}

#[cfg(test)]
mod tests;
