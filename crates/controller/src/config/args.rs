//! The clap surface ([`ControllerArgs`]) and the value parsers its flags use.

use std::fmt::Display;
use std::net::SocketAddr;
use std::str::FromStr;

use clap::{ArgAction, Parser};
// Boolean flag-or-env parser: every bool here defaults off, so it is always
// `flag_bool::<false>` — a chart-rendered `""` keeps meaning "not enabled".
use kopiur_api::env::flag_bool;

use super::env::*;

/// The controller's command-line/environment surface. Every field is a
/// `--flag` with a `KOPIUR_*` env fallback (flag > env > default); the env
/// names are the chart contract. Raw values: empty-string filtering and
/// defaulting happen in [`ControllerArgs::resolve`], because the chart may
/// render an env var as `""` and that has always meant "unset".
#[derive(Debug, Clone, Parser)]
#[command(
    name = "kopiur-controller",
    version,
    about = "Kopiur operator controller"
)]
pub struct ControllerArgs {
    /// Container image for mover Jobs (unset → the published default image).
    #[arg(long, env = MOVER_IMAGE_ENV)]
    pub mover_image: Option<String>,

    /// imagePullPolicy for mover Jobs: Always, IfNotPresent or Never.
    /// Unset → inferred (IfNotPresent when --mover-image is set, else the
    /// cluster default).
    // Kept a raw string (not a ValueEnum) so an empty chart value keeps
    // meaning "unset"; parsed to `PullPolicy` in `resolve()`.
    #[arg(long, env = MOVER_PULL_POLICY_ENV)]
    pub mover_pull_policy: Option<String>,

    /// Comma-separated registry Secret names set as imagePullSecrets on mover
    /// pods. Each Secret must exist in every namespace a mover runs in.
    #[arg(long, env = MOVER_IMAGE_PULL_SECRETS_ENV)]
    pub mover_image_pull_secrets: Option<String>,

    /// ServiceAccount mover Job pods run as; the controller creates it plus a
    /// RoleBinding in each Job's namespace. Unset → the namespace's `default`
    /// ServiceAccount.
    #[arg(long, env = MOVER_SERVICE_ACCOUNT_ENV)]
    pub mover_service_account: Option<String>,

    /// Name of the mover ClusterRole/Role the mover RoleBinding references.
    #[arg(long, env = MOVER_CLUSTERROLE_ENV, default_value = DEFAULT_MOVER_NAME)]
    pub mover_clusterrole: String,

    /// roleRef.kind for the mover RoleBinding: ClusterRole or Role.
    // Kept a raw string (not a ValueEnum) so an empty chart value keeps
    // meaning "default"; parsed to `RoleKind` in `resolve()`.
    #[arg(long, env = MOVER_ROLE_KIND_ENV)]
    pub mover_role_kind: Option<String>,

    /// The operator's own namespace (the chart injects it via the downward API).
    #[arg(long = "operator-namespace", env = OPERATOR_NAMESPACE_ENV)]
    pub operator_namespace: Option<String>,

    /// Writable base dir for the controller's in-process kopia cache/logs/config.
    #[arg(long, env = KOPIA_CACHE_DIR_ENV)]
    pub kopia_cache_dir: Option<String>,

    /// Bind address for the HTTP server (/metrics, /healthz, /readyz).
    #[arg(long, env = HTTP_ADDR_ENV, default_value = HTTP_ADDR, value_parser = parse_http_addr)]
    pub http_addr: SocketAddr,

    /// Tokio worker threads (clamped to at least 1 — tokio panics on 0).
    #[arg(long, env = WORKER_THREADS_ENV, default_value_t = DEFAULT_WORKER_THREADS,
          value_parser = parse_worker_threads)]
    pub worker_threads: usize,

    /// Opt-in: stream cluster-wide list/resync via the WatchList API.
    // Not `ArgAction::SetTrue`: that action cannot consume an env value, and
    // the chart sets `KOPIUR_STREAMING_LISTS=true`/`false`. `num_args = 0..=1`
    // keeps the bare `--streaming-lists` form working.
    #[arg(long, env = STREAMING_LISTS_ENV, action = ArgAction::Set,
          num_args = 0..=1, default_value_t = false, default_missing_value = "true",
          value_parser = flag_bool::<false>)]
    pub streaming_lists: bool,

    /// Gate for self-managed webhook TLS (chart `webhook.tls.mode: self`).
    #[arg(long, env = WEBHOOK_TLS_MANAGED_ENV, action = ArgAction::Set,
          num_args = 0..=1, default_value_t = false, default_missing_value = "true",
          value_parser = flag_bool::<false>)]
    pub webhook_tls_managed: bool,

    /// Name of the webhook serving-cert Secret (self-managed TLS).
    #[arg(long, env = WEBHOOK_SECRET_NAME_ENV)]
    pub webhook_secret_name: Option<String>,

    /// Name of the webhook Service; its DNS name is the leaf cert's SAN.
    /// Unset → the secret name.
    #[arg(long, env = WEBHOOK_SERVICE_NAME_ENV)]
    pub webhook_service_name: Option<String>,

    /// ValidatingWebhookConfiguration to inject the caBundle into.
    #[arg(long, env = WEBHOOK_VALIDATING_CONFIG_ENV)]
    pub webhook_validating_config: Option<String>,

    /// MutatingWebhookConfiguration to inject the caBundle into.
    #[arg(long, env = WEBHOOK_MUTATING_CONFIG_ENV)]
    pub webhook_mutating_config: Option<String>,

    /// Lease-based leader election: only the lease holder reconciles.
    /// Required for replicaCount > 1; the chart stamps it from
    /// `controller.leaderElection.enabled`. Needs --operator-namespace (the
    /// Lease lives there) and RBAC on coordination.k8s.io leases.
    #[arg(long, env = LEADER_ELECT_ENV, action = ArgAction::Set,
          num_args = 0..=1, default_value_t = false, default_missing_value = "true",
          value_parser = flag_bool::<false>)]
    pub leader_elect: bool,

    /// Name of the leader-election Lease (in the operator's namespace). The
    /// chart sets it to the release fullname so two releases in one namespace
    /// never contend on the same Lease.
    #[arg(long, env = LEASE_NAME_ENV)]
    pub lease_name: Option<String>,

    /// Leader-election lease duration, in seconds. Unset uses the client-go
    /// defaults; unsafe timing combinations are rejected at startup. Widen the
    /// timings only if the default 10s renew window is too tight.
    #[arg(long, env = LEASE_DURATION_ENV)]
    pub lease_duration_seconds: Option<u64>,
    /// Leader-election renew deadline, in seconds.
    #[arg(long, env = RENEW_DEADLINE_ENV)]
    pub renew_deadline_seconds: Option<u64>,
    /// Leader-election renew period, in seconds.
    #[arg(long, env = RENEW_PERIOD_ENV)]
    pub renew_period_seconds: Option<u64>,
    /// Leader-election retry period, in seconds.
    #[arg(long, env = RETRY_PERIOD_ENV)]
    pub retry_period_seconds: Option<u64>,

    /// Cadence (seconds) of the orphaned work-spec ConfigMap sweep; 0 disables.
    #[arg(long, env = WORK_SPEC_SWEEP_INTERVAL_ENV,
          default_value_t = DEFAULT_WORK_SPEC_SWEEP_INTERVAL_SECS,
          value_parser = parse_sweep_interval)]
    pub work_spec_sweep_interval_secs: u64,

    /// Minimum age (seconds) before the sweep may delete a work-spec ConfigMap.
    #[arg(long, env = WORK_SPEC_SWEEP_MIN_AGE_ENV,
          default_value_t = DEFAULT_WORK_SPEC_SWEEP_MIN_AGE_SECS,
          value_parser = parse_sweep_min_age)]
    pub work_spec_sweep_min_age_secs: i64,

    /// Cap on concurrently running Snapshot-delete mover Jobs across all
    /// repositories. `0` (the default) means uncapped.
    // Raw `usize`, `0`-sentinel — resolved to
    // `ControllerConfig::max_concurrent_delete_jobs: Option<NonZeroUsize>` in
    // `ControllerArgs::resolve`.
    #[arg(long, env = MAX_CONCURRENT_DELETE_JOBS_ENV,
          default_value_t = DEFAULT_MAX_CONCURRENT_DELETE_JOBS,
          value_parser = parse_max_concurrent_delete_jobs)]
    pub max_concurrent_delete_jobs: usize,

    /// Cluster-wide cap on concurrently running mover Jobs (backups, restores,
    /// replication), on top of each repository's
    /// `spec.concurrency.maxConcurrentJobs`. `0` (the default) means uncapped;
    /// restores are always admitted.
    // Raw `usize`, `0`-sentinel — resolved to
    // `ControllerConfig::max_concurrent_jobs: Option<NonZeroUsize>` in
    // `ControllerArgs::resolve`.
    #[arg(long, env = MAX_CONCURRENT_JOBS_ENV,
          default_value_t = DEFAULT_MAX_CONCURRENT_JOBS,
          value_parser = parse_max_concurrent_jobs)]
    pub max_concurrent_jobs: usize,

    /// Per-controller cap on concurrently running reconciles. `0` means
    /// unbounded (not recommended).
    // Raw `u16`, `0`-sentinel — resolved to
    // `ControllerConfig::reconcile_concurrency: Option<NonZeroU16>` in
    // `ControllerArgs::resolve`.
    #[arg(long, env = RECONCILE_CONCURRENCY_ENV,
          default_value_t = DEFAULT_RECONCILE_CONCURRENCY,
          value_parser = parse_reconcile_concurrency)]
    pub reconcile_concurrency: u16,

    /// Seconds a Snapshot waits for a missing source PVC before it is marked
    /// Failed. `0` waits forever.
    // Raw seconds, `0`-sentinel — resolved to
    // `ControllerConfig::source_pvc_deadline: Option<Duration>` in
    // `ControllerArgs::resolve`.
    #[arg(long, env = SOURCE_PVC_DEADLINE_ENV,
          default_value_t = crate::consts::DEFAULT_SOURCE_PVC_DEADLINE.as_secs(),
          value_parser = parse_source_pvc_deadline)]
    pub source_pvc_deadline_seconds: u64,

    /// Cluster-scoped install: watch every namespace and reconcile
    /// ClusterRepository. The chart stamps it for `installScope: cluster`.
    #[arg(long, action = ArgAction::SetTrue, conflicts_with = "namespace")]
    pub cluster_scope: bool,

    /// Namespaced install: watch only this namespace and skip cluster-scoped
    /// kinds (ClusterRepository). The chart sets it for
    /// `installScope: namespaced`. Separate from --operator-namespace, which
    /// only places managed objects and the Lease.
    #[arg(long)]
    pub namespace: Option<String>,
}

/// Value parser for [`HTTP_ADDR_ENV`]/`--http-addr`. A typo'd probe address
/// must fail loudly at startup, not silently bind the default and mask the
/// operator's intent (most often a host with IPv6 disabled that needed
/// `0.0.0.0:8081`), so the message carries the what/why/fix in full. An EMPTY
/// value means "unset" (the default) — the chart can render an env var as `""`
/// (e.g. a nulled Helm value through `| quote`), and clap consults the env
/// before `resolve()`'s empty-string filter can run.
fn parse_http_addr(value: &str) -> Result<SocketAddr, String> {
    let value = if value.is_empty() { HTTP_ADDR } else { value };
    value.parse::<SocketAddr>().map_err(|_| {
        format!(
            "KOPIUR_HTTP_ADDR='{value}' is not a valid socket address; use host:port, e.g. \
             [::]:8081 or 0.0.0.0:8081 (IPv4-only hosts); unset it to use the default \
             [::]:8081"
        )
    })
}

/// The shared shape of every numeric flag-or-env parser here: empty ≡ unset
/// (→ `default`; the chart can render an env var as `""`), otherwise `T` or a
/// what/why/fix error naming the env var, what a valid value looks like
/// (`hint`), and the default.
pub(super) fn parse_or_default<T: FromStr + Display>(
    value: &str,
    default: T,
    env: &str,
    noun: &str,
    hint: &str,
) -> Result<T, String> {
    if value.is_empty() {
        return Ok(default);
    }
    value.parse::<T>().map_err(|_| {
        format!(
            "{env}='{value}' is not a valid {noun}; {hint}; unset it to use the default {default}"
        )
    })
}

/// Value parser for [`WORK_SPEC_SWEEP_INTERVAL_ENV`]; `0` disables the sweep.
fn parse_sweep_interval(value: &str) -> Result<u64, String> {
    parse_or_default(
        value,
        DEFAULT_WORK_SPEC_SWEEP_INTERVAL_SECS,
        "KOPIUR_WORK_SPEC_SWEEP_INTERVAL_SECS",
        "interval",
        "use a number of seconds (0 disables the sweep)",
    )
}

/// Value parser for [`WORK_SPEC_SWEEP_MIN_AGE_ENV`]; negative values are
/// clamped to 0 in `resolve()`.
fn parse_sweep_min_age(value: &str) -> Result<i64, String> {
    parse_or_default(
        value,
        DEFAULT_WORK_SPEC_SWEEP_MIN_AGE_SECS,
        "KOPIUR_WORK_SPEC_SWEEP_MIN_AGE_SECS",
        "age",
        "use a number of seconds",
    )
}

/// Value parser for [`MAX_CONCURRENT_DELETE_JOBS_ENV`]. Empty means "unset" (→
/// the default, uncapped); `0` is explicitly valid and ALSO means uncapped —
/// matching this repo's `threshold: 0`-disables idiom
/// (`kopiur_api::consts::effective_mass_deletion_threshold`). Only garbage
/// (not a non-negative integer) is rejected.
fn parse_max_concurrent_delete_jobs(value: &str) -> Result<usize, String> {
    parse_or_default(
        value,
        DEFAULT_MAX_CONCURRENT_DELETE_JOBS,
        "KOPIUR_MAX_CONCURRENT_DELETE_JOBS",
        "job count",
        "use a non-negative integer (0 = uncapped)",
    )
}

/// Value parser for [`MAX_CONCURRENT_JOBS_ENV`]. Empty means "unset" (→ the
/// default, uncapped); `0` is explicitly valid and ALSO means uncapped, matching
/// the CRD field it backstops (`kopiur_api::consts::effective_max_concurrent_jobs`
/// collapses `0` to `None` for exactly the same reason). Only garbage (not a
/// non-negative integer) is rejected — loudly, because silently defaulting a
/// typo'd cap to "uncapped" would leave an operator believing a backstop is in
/// place that is not.
pub(super) fn parse_max_concurrent_jobs(value: &str) -> Result<usize, String> {
    parse_or_default(
        value,
        DEFAULT_MAX_CONCURRENT_JOBS,
        "KOPIUR_MAX_CONCURRENT_JOBS",
        "job count",
        "use a non-negative integer (0 = uncapped); it is a cluster-wide cap on top of each \
         repository's spec.concurrency.maxConcurrentJobs",
    )
}

/// Value parser for [`RECONCILE_CONCURRENCY_ENV`]. Empty means "unset" (→ the
/// BOUNDED default — falling back to unbounded here would silently reopen the
/// EMFILE hole the default exists to close); `0` is explicitly valid and means
/// unbounded (the deliberate escape hatch). Only garbage is rejected.
fn parse_reconcile_concurrency(value: &str) -> Result<u16, String> {
    parse_or_default(
        value,
        DEFAULT_RECONCILE_CONCURRENCY,
        "KOPIUR_RECONCILE_CONCURRENCY",
        "reconcile cap",
        "use an integer 0-65535, e.g. 8 (0 = unbounded)",
    )
}

/// Value parser for [`SOURCE_PVC_DEADLINE_ENV`]. Empty means "unset" (→ the
/// bounded default); `0` is explicitly valid and means "park indefinitely,
/// never flip to Failed" — the repo's `0`-disables idiom. Only garbage is
/// rejected, loudly.
fn parse_source_pvc_deadline(value: &str) -> Result<u64, String> {
    parse_or_default(
        value,
        crate::consts::DEFAULT_SOURCE_PVC_DEADLINE.as_secs(),
        SOURCE_PVC_DEADLINE_ENV,
        "deadline",
        "use a number of seconds (0 = wait forever)",
    )
}

/// Value parser for [`WORKER_THREADS_ENV`]/`--worker-threads`: empty ≡ unset
/// (→ the default, matching the pre-clap tolerance for a blanked env var);
/// garbage still fails loudly with the what/why/fix.
fn parse_worker_threads(value: &str) -> Result<usize, String> {
    parse_or_default(
        value,
        DEFAULT_WORKER_THREADS,
        "KOPIUR_WORKER_THREADS",
        "thread count",
        "use a positive integer, e.g. 2",
    )
}
