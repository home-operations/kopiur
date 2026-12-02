//! Hook execution (ADR §4.8): `SnapshotPolicy.spec.hooks` run **in the
//! controller**, around the mover Job — `beforeSnapshot` (quiesce) to completion
//! before the Job is created, `afterSnapshot` (resume/notify) once the Job is
//! terminal. The mover never runs hooks (it only carries the plan summary for
//! observability).
//!
//! The per-hook dispatch is an **exhaustive `match`** over the externally-tagged
//! [`Hook`] enum (no `_ =>`): a new hook form cannot compile until it is given an
//! execution. Outcomes are two-layered: a kube/API problem is a reconcile
//! [`Error`] (transient, requeued), while the hook itself failing is a
//! *business* outcome ([`HookFailure`]) the Snapshot reconciler turns into a
//! `HooksSucceeded=False` condition + Failed phase (unless the hook opted into
//! `continueOnFailure`).
//!
//! `afterSnapshot` hooks run whether the backup succeeded **or failed**: the
//! canonical pairing is quiesce/resume, and a database left locked because the
//! backup failed would turn one incident into two.

use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;
use kube::api::{AttachParams, ListParams, ObjectMeta, PostParams};
use kube::{Api, ResourceExt};
use tokio::io::AsyncReadExt;

use kopiur_api::common::PodSelector;
use kopiur_api::snapshot_policy::{Hook, HttpRequestHook, RunJobHook, WorkloadExecHook};

use crate::context::Context;
use crate::error::Result;
use crate::io;
use crate::snapshot_schedule::parse_go_duration;

/// Default per-hook timeout when `timeout` is unset. Generous enough for a
/// quiesce/flush, small enough that a wedged hook can't stall the reconciler
/// worker for long.
pub const DEFAULT_HOOK_TIMEOUT: Duration = Duration::from_secs(300);

/// How often a `runJob` hook's Job is polled for a terminal state.
const JOB_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Bytes of hook stderr / HTTP body kept for the failure message.
const HOOK_OUTPUT_CAP: usize = 1024;

/// Which hook list is running — drives names, condition reasons, and messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookPhase {
    /// `hooks.beforeSnapshot` — runs to completion before the mover Job exists.
    Before,
    /// `hooks.afterSnapshot` — runs once the mover Job is terminal (either way).
    After,
}

impl HookPhase {
    /// The spec list name, for messages (`beforeSnapshot` / `afterSnapshot`).
    pub fn list_name(self) -> &'static str {
        match self {
            HookPhase::Before => "beforeSnapshot",
            HookPhase::After => "afterSnapshot",
        }
    }

    /// The condition/Event reason for an aborting failure in this phase.
    pub fn failed_reason(self) -> &'static str {
        match self {
            HookPhase::Before => "PreHookFailed",
            HookPhase::After => "PostHookFailed",
        }
    }

    /// The child-Job name infix for `runJob` hooks (`prehook` / `posthook`).
    fn job_infix(self) -> &'static str {
        match self {
            HookPhase::Before => "prehook",
            HookPhase::After => "posthook",
        }
    }
}

/// An aborting hook failure: which hook, which form, and an actionable why.
#[derive(Debug, Clone)]
pub struct HookFailure {
    /// Zero-based index into the phase's hook list.
    pub index: usize,
    /// The hook form (`Hook::kind_str`).
    pub kind: &'static str,
    /// What failed and why (command stderr / Job state / HTTP status).
    pub message: String,
}

impl HookFailure {
    /// The full what/why/fix message for the condition + Event.
    pub fn condition_message(&self, phase: HookPhase, policy_name: &str) -> String {
        format!(
            "{} hook #{} ({}) failed: {}. Fix: correct SnapshotPolicy `{policy_name}` \
             spec.hooks.{}, or set continueOnFailure: true on the hook",
            phase.list_name(),
            self.index,
            self.kind,
            self.message,
            phase.list_name(),
        )
    }
}

/// Run a phase's hooks in order. Returns `Ok(None)` when every hook passed (or
/// failed with `continueOnFailure: true` — logged and recorded by the caller's
/// condition, never silently dropped), `Ok(Some(failure))` for the first
/// aborting failure, and `Err` only for cluster-IO problems (transient).
pub async fn run_hooks(
    ctx: &Context,
    namespace: &str,
    owner: &k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference,
    snapshot_name: &str,
    hooks: &[Hook],
    phase: HookPhase,
) -> Result<Option<HookFailure>> {
    for (index, hook) in hooks.iter().enumerate() {
        // Exhaustive: a new Hook form must be executed (and given a
        // continueOnFailure read) before this compiles.
        let (outcome, continue_on_failure) = match hook {
            Hook::WorkloadExec(h) => (
                run_workload_exec(ctx, namespace, h).await?,
                h.continue_on_failure,
            ),
            Hook::RunJob(h) => (
                run_job_hook(ctx, namespace, owner, snapshot_name, phase, index, h).await?,
                h.continue_on_failure,
            ),
            Hook::HttpRequest(h) => (run_http_hook(h).await, h.continue_on_failure),
        };
        if let Err(message) = outcome {
            if continue_on_failure {
                tracing::warn!(
                    snapshot = %snapshot_name,
                    hook = index,
                    kind = hook.kind_str(),
                    phase = phase.list_name(),
                    %message,
                    "hook failed; continuing (continueOnFailure: true)"
                );
                continue;
            }
            return Ok(Some(HookFailure {
                index,
                kind: hook.kind_str(),
                message,
            }));
        }
        tracing::info!(
            snapshot = %snapshot_name,
            hook = index,
            kind = hook.kind_str(),
            phase = phase.list_name(),
            "hook completed"
        );
    }
    Ok(None)
}

/// The effective timeout for a hook (`timeout` parsed, else the default).
fn hook_timeout(timeout: Option<&str>) -> Duration {
    timeout
        .and_then(parse_go_duration)
        .unwrap_or(DEFAULT_HOOK_TIMEOUT)
}

/// Pick the workload pod a `workloadExec` hook execs into: a `Running` pod
/// matching the selector. Pure over the listed pods; returns the actionable
/// hook-failure message when nothing usable matches.
pub fn pick_exec_pod<'a>(
    pods: &'a [Pod],
    selector_query: &str,
    namespace: &str,
) -> std::result::Result<&'a Pod, String> {
    if pods.is_empty() {
        return Err(format!(
            "no pod matches the hook podSelector (`{selector_query}`) in namespace \
             `{namespace}`. Fix: scale the workload up or fix the selector"
        ));
    }
    pods.iter()
        .find(|p| {
            p.status
                .as_ref()
                .and_then(|s| s.phase.as_deref())
                .is_some_and(|ph| ph == "Running")
        })
        .ok_or_else(|| {
            format!(
                "no running pod matches the hook podSelector (`{selector_query}`) in namespace \
                 `{namespace}` ({} matched, none Running); an exec hook needs a running pod",
                pods.len()
            )
        })
}

/// Exec the hook command in a matched workload pod/container, waiting for its
/// exit status (bounded by the hook timeout). The inner `Err(String)` is the
/// hook failing (non-zero exit, bad selector, timeout); the outer `Err` is kube IO.
async fn run_workload_exec(
    ctx: &Context,
    namespace: &str,
    hook: &WorkloadExecHook,
) -> Result<std::result::Result<(), String>> {
    let PodSelector {
        pod_selector,
        container,
    } = &hook.selector;
    let query = kopiur_api::expand::label_selector_string(pod_selector);
    if query.is_empty() {
        return Ok(Err(
            "the hook podSelector is empty. Fix: set matchLabels or matchExpressions that \
             select the pod to exec into"
                .to_string(),
        ));
    }
    // Two Api handles over the same Pods, deliberately on DIFFERENT clients:
    // the unary LIST rides the hardened client (its 305s read timeout bounds a
    // stalled apiserver — an untimed list here would pin this reconcile slot,
    // recreating exactly the starvation the concurrency cap bounds), while the
    // exec WebSocket rides the read-timeout-EXEMPT client, because a quiesce
    // command legitimately stays silent longer than the hardened read window
    // (see Context::exec_client). `pods_exec` must never serve unary calls.
    let pods: Api<Pod> = Api::namespaced(ctx.client.clone(), namespace);
    let pods_exec: Api<Pod> = Api::namespaced(ctx.exec_client.clone(), namespace);
    let listed = pods.list(&ListParams::default().labels(&query)).await?;
    let pod = match pick_exec_pod(&listed.items, &query, namespace) {
        Ok(p) => p,
        Err(msg) => return Ok(Err(msg)),
    };
    let pod_name = pod.name_any();

    let mut params = AttachParams::default().stdout(false).stderr(true);
    if let Some(c) = container {
        params = params.container(c.clone());
    }
    let timeout = hook_timeout(hook.timeout.as_deref());
    let exec = pods_exec.exec(&pod_name, hook.command.clone(), &params);
    let mut attached = match tokio::time::timeout(timeout, exec).await {
        Ok(Ok(a)) => a,
        Ok(Err(e)) => return Err(e.into()),
        Err(_) => {
            return Ok(Err(format!(
                "exec into pod `{pod_name}` did not start within {timeout:?}"
            )));
        }
    };

    // Drain stderr (bounded) so a chatty command can't stall on a full pipe,
    // then read the exit status from the websocket status channel.
    let mut stderr_buf = Vec::new();
    let drained = async {
        if let Some(mut stderr) = attached.stderr() {
            let _ = (&mut stderr)
                .take(HOOK_OUTPUT_CAP as u64)
                .read_to_end(&mut stderr_buf)
                .await;
        }
        attached.take_status()?.await
    };
    let status = match tokio::time::timeout(timeout, drained).await {
        Ok(s) => s,
        Err(_) => {
            return Ok(Err(format!(
                "command {:?} in pod `{pod_name}` did not finish within {timeout:?}. Fix: raise \
                 the hook `timeout` or make the command faster",
                hook.command
            )));
        }
    };
    let stderr_tail = String::from_utf8_lossy(&stderr_buf).trim().to_string();
    match status {
        Some(s) if s.status.as_deref() == Some("Success") => Ok(Ok(())),
        Some(s) => {
            let detail = s.message.unwrap_or_else(|| "non-zero exit".to_string());
            Ok(Err(if stderr_tail.is_empty() {
                format!(
                    "command {:?} in pod `{pod_name}` failed: {detail}",
                    hook.command
                )
            } else {
                format!(
                    "command {:?} in pod `{pod_name}` failed: {detail}; stderr: {stderr_tail}",
                    hook.command
                )
            }))
        }
        None => Ok(Err(format!(
            "exec into pod `{pod_name}` returned no status (connection closed early)"
        ))),
    }
}

/// The user's hook `JobSpec`, with `ttlSecondsAfterFinished` defaulted so the
/// finished Job self-reaps — as every other Job the operator builds already does
/// (mover, maintenance, verification, replication). Pure, so the default is unit-tested.
///
/// The ownerRef is NOT a cleanup mechanism here: the owner is a `Snapshot`, a per-RUN
/// CR retained for the whole GFS window because it owns the kopia snapshot via a
/// finalizer. Left to ownerRef GC, a completed hook Job and its Pod would linger for
/// months — one pair per hook, per backup, forever — which is the projected-credential
/// leak (#240) in a different object. An explicit value is honored, so a user who
/// wants the Job kept for post-mortem still can.
fn hook_job_spec(hook: &RunJobHook) -> k8s_openapi::api::batch::v1::JobSpec {
    let mut spec = hook.job_spec.clone();
    spec.ttl_seconds_after_finished = spec
        .ttl_seconds_after_finished
        .or(Some(kopiur_api::common::DEFAULT_JOB_TTL_SECONDS as i32));
    spec
}

/// A `runJob` hook's Job name — `<snapshot>-<pre|post>-<index>` capped to
/// [`kopiur_api::consts::JOB_NAME_MAX`] (#547) — and, when it differs, the
/// `capped_name` (63) name the previous release used, which an in-flight hook Job
/// may still carry.
pub(crate) fn hook_job_names(
    snapshot_name: &str,
    phase: HookPhase,
    index: usize,
) -> (String, Option<String>) {
    let full = format!("{snapshot_name}-{}-{index}", phase.job_infix());
    let current = crate::naming::capped_job_name(&full);
    let legacy = crate::naming::legacy_job_name(&crate::naming::capped_name(&full), &current);
    (current, legacy)
}

/// Materialize the hook's `JobSpec` as a one-shot Job owned by the Snapshot, then
/// wait for it to finish (bounded by the hook timeout).
async fn run_job_hook(
    ctx: &Context,
    namespace: &str,
    owner: &k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference,
    snapshot_name: &str,
    phase: HookPhase,
    index: usize,
    hook: &RunJobHook,
) -> Result<std::result::Result<(), String>> {
    let (current, legacy) = hook_job_names(snapshot_name, phase, index);
    let jobs: Api<Job> = Api::namespaced(ctx.client.clone(), namespace);
    // #547 upgrade: a hook Job the previous release created under its 63-char
    // name IS this hook's run. Reuse it rather than run a side-effecting hook twice.
    let name = match legacy {
        Some(legacy) if jobs.get_opt(&legacy).await?.is_some() => legacy,
        Some(_) | None => current,
    };
    let job = Job {
        metadata: ObjectMeta {
            name: Some(name.clone()),
            namespace: Some(namespace.to_string()),
            labels: Some(io::child_labels(&[(
                "kopiur.home-operations.com/op",
                "hook",
            )])),
            owner_references: Some(vec![owner.clone()]),
            ..Default::default()
        },
        spec: Some(hook_job_spec(hook)),
        status: None,
    };
    // Create-or-reuse: a requeue between create and terminal must watch the
    // SAME Job, not spawn a second run of a side-effecting hook.
    match jobs.create(&PostParams::default(), &job).await {
        Ok(_) => {}
        Err(kube::Error::Api(e)) if e.code == 409 => {}
        Err(e) => return Err(e.into()),
    }

    let timeout = hook_timeout(hook.timeout.as_deref());
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let current = jobs.get(&name).await?;
        match crate::snapshot::job_terminal_state(&current) {
            Some(true) => return Ok(Ok(())),
            Some(false) => {
                return Ok(Err(format!(
                    "hook Job `{name}` failed. See `kubectl logs -n {namespace} \
                     --selector=job-name={name}` for its output"
                )));
            }
            None => {
                if tokio::time::Instant::now() >= deadline {
                    return Ok(Err(format!(
                        "hook Job `{name}` did not finish within {timeout:?}. Fix: raise the hook \
                         `timeout`, or check its pod with `kubectl describe job -n \
                         {namespace} {name}`"
                    )));
                }
                tokio::time::sleep(JOB_POLL_INTERVAL).await;
            }
        }
    }
}

/// Issue the hook's HTTP request. URL userinfo (`https://user:pass@host/…`) is
/// extracted into Basic auth explicitly — relying on implicit client handling
/// would silently drop credentials. Non-2xx (and transport errors) are hook
/// failures, never reconcile errors: the endpoint is the user's system.
async fn run_http_hook(hook: &HttpRequestHook) -> std::result::Result<(), String> {
    let mut url = reqwest::Url::parse(&hook.url)
        .map_err(|e| format!("hook url {:?} is not a valid URL: {e}", hook.url))?;
    let (user, pass) = (
        url.username().to_string(),
        url.password().map(str::to_string),
    );
    if !user.is_empty() {
        // Move credentials out of the URL and into the Authorization header.
        let _ = url.set_username("");
        let _ = url.set_password(None);
    }
    let method = match hook.method.as_deref() {
        None => reqwest::Method::POST,
        Some(m) => reqwest::Method::from_bytes(m.to_ascii_uppercase().as_bytes())
            .map_err(|_| format!("hook method {m:?} is not a valid HTTP method"))?,
    };
    let timeout = hook_timeout(hook.timeout.as_deref());
    // Parse and validate every hook header up front. A malformed name or value
    // is the user's mistake to fix — a *business* error, exactly like the url
    // and method above — so it must surface BEFORE any network I/O (the shared
    // client build included), never as a request that reaches the endpoint and
    // fails there. An explicit Authorization header also SUPPRESSES the
    // URL-userinfo basic auth below (admission rejects the combination; this
    // guard keeps runtime sane if the webhook was bypassed — reqwest's
    // .header() appends, and two Authorization headers is never what anyone
    // wants).
    let explicit_authz = hook
        .headers
        .iter()
        .any(|h| h.name.eq_ignore_ascii_case("authorization"));
    let mut headers = Vec::with_capacity(hook.headers.len());
    for h in &hook.headers {
        let name = reqwest::header::HeaderName::from_bytes(h.name.as_bytes()).map_err(|_| {
            format!(
                "hook header name {:?} is not a valid HTTP header name",
                h.name
            )
        })?;
        let value = reqwest::header::HeaderValue::from_str(&h.value).map_err(|_| {
            format!(
                "hook header {:?} has an invalid value (control characters are not allowed)",
                h.name
            )
        })?;
        headers.push((name, value));
    }
    // One process-wide client: building a reqwest::Client per invocation
    // minted a fresh connection pool + TLS stack + resolver (its own fds)
    // every time a hook fired. The per-hook timeout moves to the REQUEST so
    // the shared client stays timeout-neutral. `Client::new()` panics only on
    // TLS-backend init failure, which the old per-call builder would have hit
    // identically on every invocation.
    static HOOK_HTTP_CLIENT: std::sync::LazyLock<reqwest::Client> =
        std::sync::LazyLock::new(reqwest::Client::new);
    let mut req = HOOK_HTTP_CLIENT
        .request(method.clone(), url.clone())
        .timeout(timeout);
    if !user.is_empty() && !explicit_authz {
        req = req.basic_auth(&user, pass.as_deref());
    }
    if let Some(body) = &hook.body {
        req = req.body(body.clone());
    }
    for (name, value) in headers {
        req = req.header(name, value);
    }
    let resp = req.send().await.map_err(|e| {
        format!(
            "{method} {url} failed: {e}. Check that the endpoint is reachable from the \
             operator within the hook timeout ({timeout:?})"
        )
    })?;
    let status = resp.status();
    if status.is_success() {
        return Ok(());
    }
    let body = resp.text().await.unwrap_or_default();
    let snippet: String = body.chars().take(HOOK_OUTPUT_CAP).collect();
    Err(format!("{method} {url} returned {status}: {snippet}"))
}

#[cfg(test)]
mod tests;
