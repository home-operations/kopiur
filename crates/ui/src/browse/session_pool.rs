//! Bounding what browse can ask of the cluster: a semaphore over session-pod
//! creation, single-flight so concurrent clicks on the same snapshot start one
//! pod rather than several, and per-identity plus global caps on in-flight
//! `pods/exec` calls.
//!
//! # Why there is no session cache in here
//!
//! Browse sessions are shared with `kubectl kopiur browse`: the Job is the only
//! record of one, its name is derived deterministically from the repository, and
//! either front end may create or delete it at any moment. A map of "sessions I
//! believe exist" would therefore be a map of guesses — it would hand the SPA a
//! pod name that a `kubectl kopiur session end` deleted a second earlier, and
//! nothing in this process would ever learn otherwise. Every request instead
//! re-asks the apiserver with
//! [`find_session_job`](kopiur_ops::browse::session::find_session_job), under
//! the caller's own credentials, and this type holds only the *bounds*: how many
//! pods may be starting, and how many execs may be in flight.

use std::collections::HashMap;
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use kube::ResourceExt;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};

use kopiur_api::common::RepositoryKind;
use kopiur_ui_model::views::SessionInfo;

use crate::api::problem::{ApiError, problem};
use crate::config::{SessionLimits, WireLimits};
use crate::metrics::UiMetrics;

/// Above this many per-identity semaphores, idle ones are pruned on the next
/// acquisition.
///
/// The map is keyed by impersonated username, so without a prune a long-running
/// UI in a large org accumulates one `Semaphore` per person who ever opened a
/// directory. The threshold only decides *when* the sweep runs; what it removes
/// is exact (an entry nobody holds a permit from and which is back at full
/// capacity), so a lower or higher value changes cost, never correctness.
const IDENTITY_SEMAPHORE_PRUNE_AT: usize = 64;

/// Which browse session a request wants: one warm pod per repository, in the
/// namespace the session runs in.
///
/// The repository — not the snapshot — is the unit, because one session pod
/// holds one repository connection open and can read every snapshot in it. Two
/// people browsing two snapshots of the same repository share a pod; the same
/// repository browsed from two namespaces does not, because the session Job
/// lives beside the `Snapshot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionKey {
    /// Namespace the session Job runs in (the `Snapshot`'s namespace).
    pub namespace: String,
    /// Which repository CRD kind holds the snapshot.
    pub kind: RepositoryKind,
    /// The repository object's own namespace (`None` for `ClusterRepository`).
    pub repo_namespace: Option<String>,
    /// The repository object's name.
    pub repo_name: String,
}

/// Hashed through [`RepositoryKind::kind_str`] because `RepositoryKind` derives
/// `PartialEq`/`Eq` but not `Hash`, and the CRD kinds are not this crate's to
/// change. Hashing the same field the equality derive compares keeps the
/// `Hash`/`Eq` contract intact.
impl Hash for SessionKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.namespace.hash(state);
        self.kind.kind_str().hash(state);
        self.repo_namespace.hash(state);
        self.repo_name.hash(state);
    }
}

/// The start and exec bounds shared by every browse request.
///
/// Three independent limits, each guarding a different scarce thing:
///
/// * `starts` — how many session **pods** may be being created at once. A burst
///   of clicks across many repositories otherwise turns into a burst of Jobs.
/// * the per-key single-flight lock — how many creations may race for the *same*
///   repository: one. Without it, ten clicks on one snapshot all miss the
///   find-or-create lookup together and all try to create the same Job, and nine
///   of them get a 409 they have to unwind.
/// * `exec_global` / per-identity — how many `pods/exec` calls may be open at
///   once, in total and for one person. Each one is a websocket to the
///   apiserver and a kopia process in the session pod; a download holds its
///   permit for the whole transfer.
#[derive(Debug)]
pub struct SessionPool {
    starts: Arc<Semaphore>,
    inflight: std::sync::Mutex<HashMap<SessionKey, Arc<tokio::sync::Mutex<()>>>>,
    exec_global: Arc<Semaphore>,
    exec_per_identity: std::sync::Mutex<HashMap<String, Arc<Semaphore>>>,
    /// In-flight execs, mirrored onto `kopiur_ui_exec_inflight`. Separate from
    /// the semaphore's own count because a gauge wants "how many are running",
    /// which `available_permits` only answers by subtraction from a limit the
    /// metric would then have to know.
    exec_inflight: Arc<AtomicUsize>,
    limits: SessionLimits,
}

impl SessionPool {
    /// Build the pool from the resolved `KOPIUR_UI_MAX_*` limits.
    pub fn new(limits: SessionLimits) -> Self {
        Self {
            starts: Arc::new(Semaphore::new(limits.max_starts)),
            inflight: std::sync::Mutex::new(HashMap::new()),
            exec_global: Arc::new(Semaphore::new(limits.max_exec_global)),
            exec_per_identity: std::sync::Mutex::new(HashMap::new()),
            exec_inflight: Arc::new(AtomicUsize::new(0)),
            limits,
        }
    }

    /// Find-or-create a session for one key, with at most one creation in flight
    /// per key and at most `max_starts` creations in flight overall.
    ///
    /// `existing` runs first, **under the key's lock**: that ordering is the
    /// whole point. A caller that arrives while another is starting the same
    /// session waits, and then finds the session that caller just made — so the
    /// expensive `work` future runs once per key, not once per click. `work` is
    /// only reached when `existing` answered `None`, and only while holding a
    /// `starts` permit.
    ///
    /// Returns the session and whether it was reused (`true` when `existing`
    /// produced it).
    ///
    /// # Errors
    ///
    /// Whatever `existing` or `work` returned; plus [`ApiError`] if the pool was
    /// shut down, which cannot happen — nothing closes these semaphores.
    pub async fn ensure<T, E, Look, LookFut, Work, WorkFut>(
        &self,
        key: &SessionKey,
        existing: Look,
        work: Work,
    ) -> Result<(T, bool), E>
    where
        E: From<ApiError>,
        Look: FnOnce() -> LookFut,
        LookFut: Future<Output = Result<Option<T>, E>>,
        Work: FnOnce() -> WorkFut,
        WorkFut: Future<Output = Result<T, E>>,
    {
        let lock = self.key_lock(key);
        let _guard = lock.lock().await;

        if let Some(found) = existing().await? {
            return Ok((found, true));
        }

        let _permit = self
            .starts
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| E::from(pool_closed("session starts")))?;
        let started = work().await?;
        Ok((started, false))
    }

    /// The per-key lock, created on first use.
    ///
    /// Entries are never removed: a key is a `(namespace, repository)` pair, so
    /// the map is bounded by the repositories in the cluster rather than by
    /// traffic, and each entry is a `Mutex<()>` behind an `Arc`. Dropping them
    /// would need refcount bookkeeping to avoid handing two callers two
    /// different locks for one key — the exact race the map exists to prevent.
    fn key_lock(&self, key: &SessionKey) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.lock_inflight();
        map.entry(key.clone()).or_default().clone()
    }

    /// Take one in-flight `pods/exec` slot for `user`, or refuse.
    ///
    /// Both caps are `try_acquire`, never a wait: a browse request that queued
    /// behind four downloads would hold an HTTP connection and a `kube::Client`
    /// for as long as they run, and the honest answer to "the exec budget is
    /// full" is 429 with a retry, not a socket held open for ten minutes.
    ///
    /// The global permit is taken first so that a request refused by the global
    /// cap does not consume — and immediately release — a per-identity slot.
    ///
    /// # Errors
    ///
    /// A 429 `urn:kopiur:problem:too-many-requests` naming which cap was hit.
    pub fn exec_permit(
        &self,
        user: &str,
        metrics: &Arc<UiMetrics>,
    ) -> Result<ExecPermit, ApiError> {
        let global = self
            .exec_global
            .clone()
            .try_acquire_owned()
            .map_err(|e| exec_busy(e, "kopiur-ui as a whole", self.limits.max_exec_global))?;

        let per_user = self.identity_semaphore(user);
        let user_permit = per_user
            .try_acquire_owned()
            .map_err(|e| exec_busy(e, user, self.limits.max_exec_per_identity))?;

        let inflight = self.exec_inflight.fetch_add(1, Ordering::SeqCst) + 1;
        metrics.set_exec_inflight(inflight);

        Ok(ExecPermit {
            _global: global,
            _user: user_permit,
            inflight: self.exec_inflight.clone(),
            metrics: metrics.clone(),
        })
    }

    /// This identity's exec semaphore, created on first use and swept when the
    /// map grows past [`IDENTITY_SEMAPHORE_PRUNE_AT`].
    fn identity_semaphore(&self, user: &str) -> Arc<Semaphore> {
        let mut map = self.lock_identities();
        if map.len() > IDENTITY_SEMAPHORE_PRUNE_AT {
            let max = self.limits.max_exec_per_identity;
            // `strong_count == 1` means the map holds the only handle: an
            // `OwnedSemaphorePermit` keeps its own `Arc`, so nobody can be
            // mid-exec against a semaphore this drops.
            map.retain(|_, sem| Arc::strong_count(sem) > 1 || sem.available_permits() < max);
        }
        map.entry(user.to_string())
            .or_insert_with(|| Arc::new(Semaphore::new(self.limits.max_exec_per_identity)))
            .clone()
    }

    /// Recover the single-flight map from a poisoned lock.
    ///
    /// The guarded value is a plain `HashMap` of `Arc`s, so a panic elsewhere
    /// cannot have left it half-updated in a way that matters; refusing to serve
    /// browse for the rest of the process's life would be the worse failure.
    fn lock_inflight(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<SessionKey, Arc<tokio::sync::Mutex<()>>>> {
        self.inflight.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Recover the per-identity semaphore map from a poisoned lock. See
    /// [`SessionPool::lock_inflight`].
    fn lock_identities(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Semaphore>>> {
        self.exec_per_identity
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
}

impl Default for SessionPool {
    /// A pool with the shipped default limits.
    ///
    /// Exists so `AppState` can be built in tests and before `main` has resolved
    /// the configuration. `main` constructs the real one with
    /// [`SessionPool::new`] from [`crate::config::UiConfig`].
    fn default() -> Self {
        Self::new(SessionLimits {
            ttl: Duration::from_secs(900),
            ready_timeout: Duration::from_secs(300),
            max_starts: crate::config::DEFAULT_MAX_SESSION_STARTS,
            max_exec_per_identity: crate::config::DEFAULT_MAX_EXEC_PER_IDENTITY,
            max_exec_global: crate::config::DEFAULT_MAX_EXEC_GLOBAL,
        })
    }
}

/// One in-flight `pods/exec` slot, released on drop.
///
/// A download hands this to the task writing the response body, so the slot is
/// held for the whole transfer rather than for the call that started it — which
/// is the point: what the cap bounds is concurrent kopia processes and
/// apiserver websockets, and a streaming download owns both until its last byte.
pub struct ExecPermit {
    _global: OwnedSemaphorePermit,
    _user: OwnedSemaphorePermit,
    inflight: Arc<AtomicUsize>,
    metrics: Arc<UiMetrics>,
}

/// Hand-written because [`UiMetrics`] holds OpenTelemetry instruments and is not
/// `Debug`. The counter is the only interesting part anyway; the two permits are
/// opaque tokens.
impl std::fmt::Debug for ExecPermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecPermit")
            .field("inflight", &self.inflight.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl Drop for ExecPermit {
    fn drop(&mut self) {
        let remaining = self
            .inflight
            .fetch_sub(1, Ordering::SeqCst)
            .saturating_sub(1);
        self.metrics.set_exec_inflight(remaining);
    }
}

/// 429 for an exhausted exec cap, naming the cap that was hit.
fn exec_busy(error: TryAcquireError, who: &str, limit: usize) -> ApiError {
    match error {
        TryAcquireError::NoPermits => problem(
            429,
            "too-many-requests",
            format!("Too many browse reads are already running for {who}."),
            format!("The limit is {limit} at a time; a download holds its slot until it ends."),
            "wait for a listing or download in another tab to finish, then retry, or raise \
             KOPIUR_UI_MAX_EXEC_PER_IDENTITY or KOPIUR_UI_MAX_EXEC_GLOBAL",
        ),
        TryAcquireError::Closed => pool_closed("browse execs"),
    }
}

/// A semaphore was closed, which nothing in kopiur-ui does — so this is a bug,
/// reported as one rather than silently letting the bound lapse.
fn pool_closed(what: &str) -> ApiError {
    problem(
        500,
        "internal",
        format!("kopiur-ui's limit on {what} is no longer usable."),
        "This is a kopiur-ui bug.",
        "restart kopiur-ui and report it at \
         https://github.com/home-operations/kopiur/issues with the UI's logs",
    )
}

/// Describe a session Job on the wire.
///
/// `expires_at` is read off **the Job itself** — `creationTimestamp +
/// spec.activeDeadlineSeconds` — not off this process's configuration. The
/// difference is not academic: a session started with `{"ttlSeconds": 120}`, or
/// one started by `kubectl kopiur browse` with its own TTL, or one left over
/// from a deployment whose `KOPIUR_UI_SESSION_TTL` has since changed, all have
/// lifetimes the running config knows nothing about. The SPA renders this as a
/// countdown, so a number taken from the wrong place counts down past the actual
/// death of the pod.
///
/// `activeDeadlineSeconds` is the kubelet-enforced hard stop rather than the
/// mover's own idle TTL (which is ~2 minutes shorter — see `JobLimits` in
/// `kopiur_ops::browse::session`). That direction is the safe one for a
/// countdown: it is the last moment the session could still be alive.
///
/// `None` when the Job carries no creation timestamp or no deadline — a guessed
/// expiry is worse than an absent one.
/// `limits` are the deployment's own caps, published so the SPA can refuse an
/// oversized download before navigating into a problem document it cannot read.
/// See [`WireLimits`].
pub fn session_info(job: &Job, reused: bool, limits: WireLimits) -> SessionInfo {
    SessionInfo {
        namespace: job.namespace().unwrap_or_default(),
        job: job.name_any(),
        pod: None,
        reused,
        expires_at: session_expiry(job),
        download_max_bytes: limits.download_max_bytes,
        manifest_max_bytes: limits.manifest_max_bytes,
    }
}

/// **Pure.** When the kubelet will stop this session Job:
/// `status.startTime + spec.activeDeadlineSeconds`, as RFC 3339.
///
/// # One implementation, because a Job has one deadline
///
/// This used to exist twice — here off `metadata.creationTimestamp`, and in
/// `crate::api::repositories` off `status.startTime` — so the same Job reported
/// two different expiries depending on which screen you were looking at, in two
/// different timestamp formats. The SPA renders this as a countdown, so that is
/// two different answers to "how long have I got".
///
/// `status.startTime` is the correct base: Kubernetes measures
/// `activeDeadlineSeconds` from when the Job *started*, not from when it was
/// created, so the creation-timestamp version expired early by however long the
/// pod waited to be scheduled — and it was the version the browse endpoints,
/// i.e. the ones a user actually watches, were using.
///
/// `None` when either half is missing, and the `startTime` half is a real state
/// rather than an error: a Job the scheduler has not started yet HAS no
/// deadline running, so there is no moment to count down to. An absent expiry
/// is the honest answer; a guessed one would count down from a clock that has
/// not started.
pub fn session_expiry(job: &Job) -> Option<String> {
    let started = kopiur_ops::snapshots::meta_time(job.status.as_ref()?.start_time.as_ref()?)?;
    let deadline = job.spec.as_ref()?.active_deadline_seconds?;
    started
        .checked_add_signed(chrono::Duration::try_seconds(deadline)?)
        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

/// The read path's rule for an attach that may have created a session.
///
/// `GET …/tree` and `GET …/file` check for a live session Job and then attach to
/// it, and those are two apiserver calls. In between, the Job can go away — a
/// `kubectl kopiur session end`, or, far more ordinarily, the session simply
/// reaching the end of its life, which is a normal event that needs no human at
/// all. The attach is `ExecSession::ensure`, which is find-or-**create**, so
/// losing that race silently starts a mover pod from a `GET`.
///
/// This is the undo. `reused` comes from comparing the attached Job's UID with
/// the one the pre-check saw: when they differ, the attach created a Job, so
/// `undo` deletes it and the caller gets exactly the 409 it would have got had
/// the pre-check lost the race by a millisecond. The result is that a `GET`
/// never leaves a pod running, under any interleaving.
///
/// Generic over the session payload so the branch is testable: `ExecSession` has
/// no public constructor, so a test that had to build one could not reach here.
pub async fn reuse_or_undo<S, U, Fut>(
    attached: S,
    reused: bool,
    job: &str,
    refusal: ApiError,
    undo: U,
) -> Result<S, ApiError>
where
    U: FnOnce(String) -> Fut,
    Fut: Future<Output = ()>,
{
    if reused {
        return Ok(attached);
    }
    tracing::info!(
        job,
        "a read started a browse session that was just replaced; deleting it"
    );
    undo(job.to_string()).await;
    Err(refusal)
}

#[cfg(test)]
mod tests;
