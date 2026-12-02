//! The names of every `KOPIUR_*` environment variable the controller reads,
//! with their defaults. These names are the chart contract and must never
//! change.

use super::RoleKind;

/// Container image the controller stamps into every mover `Job`. Overrides
/// [`crate::jobs::DEFAULT_MOVER_IMAGE`] when set.
pub const MOVER_IMAGE_ENV: &str = "KOPIUR_MOVER_IMAGE";

/// Explicit `imagePullPolicy` for mover `Job` pods (`Always` / `IfNotPresent`
/// / `Never`). The chart sets it from `image.mover.pullPolicy`. Unset → the
/// policy is inferred: `IfNotPresent` when [`MOVER_IMAGE_ENV`] is set (a
/// pinned, e.g. locally-loaded, image), else the cluster default. See
/// [`effective_mover_pull_policy`].
pub const MOVER_PULL_POLICY_ENV: &str = "KOPIUR_MOVER_PULL_POLICY";

/// Comma-separated NAMES of registry `Secret`s stamped as `imagePullSecrets`
/// on every mover `Job` pod and kopia server `Deployment` the controller
/// creates. The chart renders it from the merged `global.imagePullSecrets` +
/// `imagePullSecrets` (#579). Names resolve in each POD's namespace — the
/// controller never copies the Secrets, so each must exist wherever movers
/// run. Unset/empty → no `imagePullSecrets`. Parsed by
/// [`crate::jobs::parse_image_pull_secrets`] (trimmed, empties dropped,
/// deduplicated in order).
pub const MOVER_IMAGE_PULL_SECRETS_ENV: &str = "KOPIUR_MOVER_IMAGE_PULL_SECRETS";

/// ServiceAccount the mover `Job` pods run as. A dedicated least-privilege SA
/// (NOT the operator SA): the controller mints it — plus a `RoleBinding` to the
/// mover role named by [`MOVER_CLUSTERROLE_ENV`] — in each mover Job's namespace,
/// because a mover Job runs in the workload namespace where the operator SA does
/// not exist (ADR §4.12).
pub const MOVER_SERVICE_ACCOUNT_ENV: &str = "KOPIUR_MOVER_SERVICE_ACCOUNT";

/// Name of the mover `ClusterRole` (cluster install) / `Role` (namespaced install)
/// shipped by the chart, that the controller-minted per-namespace mover
/// `RoleBinding` references. Defaults to [`DEFAULT_MOVER_NAME`].
pub const MOVER_CLUSTERROLE_ENV: &str = "KOPIUR_MOVER_CLUSTERROLE";

/// `roleRef.kind` for the minted mover `RoleBinding`: `ClusterRole` for a
/// cluster-scoped install (one shared mover ClusterRole, bound per namespace) or
/// `Role` for a namespaced install (a mover Role in the operator's namespace). The
/// chart sets this from `installScope`; defaults to [`DEFAULT_MOVER_ROLE_KIND`].
pub const MOVER_ROLE_KIND_ENV: &str = "KOPIUR_MOVER_ROLE_KIND";

/// Fallback name for the mover ServiceAccount and mover Role/ClusterRole when the
/// respective env var is unset (off-chart / test runs). Matches the chart's
/// `kopiur.moverName` helper for the default release name.
pub const DEFAULT_MOVER_NAME: &str = "kopiur-mover";

/// Default `roleRef.kind` for the mover `RoleBinding` (cluster-scoped install).
pub const DEFAULT_MOVER_ROLE_KIND: RoleKind = RoleKind::ClusterRole;

/// The operator's own namespace, injected by the chart via the downward API
/// (`fieldRef: metadata.namespace`). Used as the default placement namespace for
/// a `ClusterRepository`'s managed (namespaced) `Maintenance` CR when
/// `spec.maintenance.namespace` is unset. Absent → that placement is unresolved
/// and surfaced as an actionable condition rather than guessed.
pub const OPERATOR_NAMESPACE_ENV: &str = "KOPIUR_NAMESPACE";

/// Override for the writable base directory the controller's in-process kopia
/// uses for its cache/logs/config. Defaults to
/// [`kopiur_kopia::env::DEFAULT_CACHE_DIR`] (`/var/cache/kopia`), where the chart
/// mounts an `emptyDir`; set this only when relocating that mount.
pub const KOPIA_CACHE_DIR_ENV: &str = "KOPIUR_KOPIA_CACHE_DIR";

/// Override for the address the controller's HTTP server (`/metrics`,
/// `/healthz`, `/readyz`) binds to. Unset uses [`HTTP_ADDR`], which is `[::]`
/// (dual-stack: a wildcard IPv6 bind also accepts IPv4 on Linux when
/// `net.ipv6.bindv6only=0`, the default). Set `0.0.0.0:8081` only on a host
/// where IPv6 is disabled in the pod network namespace, where a `[::]` bind
/// fails outright. The port must agree with the chart's `metrics.port`
/// (the Service/probes target that port, not whatever `KOPIUR_HTTP_ADDR`
/// happens to contain). Mirrors the webhook's `KOPIUR_WEBHOOK_ADDR`
/// (`kopiur_webhook::config::WEBHOOK_ADDR_ENV`).
pub const HTTP_ADDR_ENV: &str = "KOPIUR_HTTP_ADDR";

/// Default address the controller's HTTP server (`/metrics`, `/healthz`,
/// `/readyz`) binds to when [`HTTP_ADDR_ENV`] is unset. Dual-stack `[::]` so a
/// single bind serves both IPv4 and IPv6 kubelets; matches the chart's
/// `metrics.port` (8081).
pub const HTTP_ADDR: &str = "[::]:8081";

/// Number of tokio worker threads the controller runtime runs. The controller is
/// I/O-bound — watch streams, debounced reconciles, short idempotent kopia calls —
/// so a small fixed pool is ample. The std default (`available_parallelism`) sizes
/// the pool to the HOST core count, NOT the cgroup CPU quota, so on a large node it
/// spawns dozens of worker threads, each carrying a ~2 MiB stack AND a glibc malloc
/// arena that retains freed memory — inflating RSS for no throughput gain. The chart
/// sets this from `controller.workerThreads`; defaults to [`DEFAULT_WORKER_THREADS`].
pub const WORKER_THREADS_ENV: &str = "KOPIUR_WORKER_THREADS";

/// Fallback worker-thread count when [`WORKER_THREADS_ENV`] is unset.
/// Two covers the controller's concurrency comfortably; raise it via the chart for
/// a reconcile-heavy deployment.
pub const DEFAULT_WORKER_THREADS: usize = 2;

/// Use the Kubernetes WatchList streaming-list API for the controller's
/// cluster-wide watches, cutting peak memory during the initial list/resync by
/// streaming pages instead of buffering a full page set. Requires apiserver support
/// (the `WatchList` feature: beta in 1.32, GA in 1.34). The env/flag default is
/// off; the chart exposes it as `streamingLists` (default on, gated at startup on
/// the apiserver version — see `startup::effective_streaming_lists`).
pub const STREAMING_LISTS_ENV: &str = "KOPIUR_STREAMING_LISTS";

/// Gate for Lease-based leader election (`--leader-elect`). The chart stamps
/// the flag (from `controller.leaderElection.enabled`); the env var exists for
/// off-chart runs.
pub const LEADER_ELECT_ENV: &str = "KOPIUR_LEADER_ELECT";

/// Name of the leader-election `Lease` in the operator's namespace
/// (`--lease-name`). The chart sets it to the release fullname; defaults to
/// [`DEFAULT_LEASE_NAME`].
pub const LEASE_NAME_ENV: &str = "KOPIUR_LEASE_NAME";

/// Fallback leader-election `Lease` name when [`LEASE_NAME_ENV`] is unset.
pub const DEFAULT_LEASE_NAME: &str = "kopiur-leader";

/// Seconds a held Lease is honored without an observed change. See
/// [`LeaseTimings`]; unset uses [`crate::leader::LEASE_DURATION`].
pub const LEASE_DURATION_ENV: &str = "KOPIUR_LEASE_DURATION_SECONDS";
/// Seconds in the renew WINDOW (a budget for a round of attempts, not one
/// attempt's timeout). Unset uses [`crate::leader::RENEW_DEADLINE`].
pub const RENEW_DEADLINE_ENV: &str = "KOPIUR_RENEW_DEADLINE_SECONDS";
/// Seconds between SUCCESSFUL renew rounds. Unset uses
/// [`crate::leader::RENEW_PERIOD`].
pub const RENEW_PERIOD_ENV: &str = "KOPIUR_RENEW_PERIOD_SECONDS";
/// Seconds between retries inside a renew window, and the standby poll
/// interval. Unset uses [`crate::leader::RETRY_PERIOD`].
pub const RETRY_PERIOD_ENV: &str = "KOPIUR_RETRY_PERIOD_SECONDS";

// --- Self-managed webhook TLS (`webhook.tls.mode: self`) --------------------
//
// In `self` mode the controller — not cert-manager — owns the webhook serving
// certificate: it mints a CA + leaf into the serving Secret and injects the CA
// into each webhook configuration's `caBundle` (see [`crate::webhook_tls`]). The
// chart sets these only in `self` mode; absent/false, the controller does no
// webhook-TLS work (cert-manager or a manually-supplied cert is in charge).

/// Gate: when truthy, the controller manages the webhook serving cert.
pub const WEBHOOK_TLS_MANAGED_ENV: &str = "KOPIUR_WEBHOOK_TLS_MANAGED";
/// Name of the `kubernetes.io/tls` Secret the controller mints and the webhook
/// pod mounts. Defaults to [`DEFAULT_WEBHOOK_SECRET_NAME`].
pub const WEBHOOK_SECRET_NAME_ENV: &str = "KOPIUR_WEBHOOK_SECRET_NAME";
/// Name of the webhook `Service` — its DNS name is the leaf cert's SAN.
pub const WEBHOOK_SERVICE_NAME_ENV: &str = "KOPIUR_WEBHOOK_SERVICE_NAME";
/// Name of the `ValidatingWebhookConfiguration` to inject `caBundle` into.
pub const WEBHOOK_VALIDATING_CONFIG_ENV: &str = "KOPIUR_WEBHOOK_VALIDATING_CONFIG";
/// Name of the `MutatingWebhookConfiguration` to inject `caBundle` into.
pub const WEBHOOK_MUTATING_CONFIG_ENV: &str = "KOPIUR_WEBHOOK_MUTATING_CONFIG";

/// Fallback Secret name when [`WEBHOOK_SECRET_NAME_ENV`] is unset; matches the
/// chart's `webhook.tls.secretName` default.
pub const DEFAULT_WEBHOOK_SECRET_NAME: &str = "kopiur-webhook-tls";

/// Cadence (seconds) of the orphaned-object sweep ([`crate::sweep`]): reaps
/// mover work-spec ConfigMaps whose Job is already gone (TTL-reaped before the
/// reconciler could observe it, or left behind by operator versions that never
/// deleted them) AND legacy per-run projected credential Secrets left behind
/// by pre-stable-naming versions (#231). `0` disables the sweep.
/// Defaults to [`DEFAULT_WORK_SPEC_SWEEP_INTERVAL_SECS`]. Reachable via the
/// chart's `controller.extraEnv`.
pub const WORK_SPEC_SWEEP_INTERVAL_ENV: &str = "KOPIUR_WORK_SPEC_SWEEP_INTERVAL_SECS";

/// Fallback sweep cadence when [`WORK_SPEC_SWEEP_INTERVAL_ENV`] is unset: 6h.
/// The transition-time cleanup in the reconcilers handles the steady state;
/// the sweep is a backstop, so a slow cadence is ample.
pub const DEFAULT_WORK_SPEC_SWEEP_INTERVAL_SECS: u64 = 6 * 60 * 60;

/// Minimum age (seconds) a sweep victim (work-spec ConfigMap / legacy
/// projected credential Secret) must reach before the sweep may reap it,
/// closing the applied-before-Job window (the objects and the Job are applied
/// in sequence) and any controller-crash-mid-spawn gap.
/// Defaults to [`DEFAULT_WORK_SPEC_SWEEP_MIN_AGE_SECS`]; lower it only in
/// tests. Reachable via the chart's `controller.extraEnv`.
pub const WORK_SPEC_SWEEP_MIN_AGE_ENV: &str = "KOPIUR_WORK_SPEC_SWEEP_MIN_AGE_SECS";

/// Fallback sweep minimum age when [`WORK_SPEC_SWEEP_MIN_AGE_ENV`] is unset: 1h
/// (a spawned run's Job lands within seconds of its ConfigMap; 1h is a
/// comfortable margin over any apply/crash window).
pub const DEFAULT_WORK_SPEC_SWEEP_MIN_AGE_SECS: i64 = 3600;

/// Cap on concurrently RUNNING `Snapshot`-delete BATCH mover Jobs across every
/// repository the controller manages (the operator's own GFS-retention prunes
/// included), checked with each repository's own cap before a new batch fires
/// (`crate::pool::DeleteAdmissionLedger`). Bounds how much delete traffic a
/// mass-deletion wave (or an incident's retroactive prune) can put on the
/// backend at once; it does NOT bound how many `Snapshot`s one batch Job
/// deletes (see `crate::snapshot::MAX_BATCH_MEMBERS`), nor does it gate
/// whether a deletion is allowed at all — that is
/// `Repository`/`ClusterRepository` `spec.deletionProtection.threshold`.
///
/// `0` (or unset) means no cluster-wide cap — the default. The PRIMARY
/// protection is per repository: a mass-deletion wave drains as batch Jobs of
/// up to `crate::snapshot::MAX_BATCH_MEMBERS` members, at most
/// `spec.concurrency.maxConcurrentDeleteJobs` (default 1) of them live per
/// repository at a time, each deleting its members in one bulk kopia call. This
/// cluster-wide cap is an opt-in backstop for a resource-constrained cluster,
/// not a load-bearing safety mechanism — a small value risks head-of-line
/// blocking every OTHER repository's deletions behind one slow or failing one. Reachable via
/// the chart's top-level `maxConcurrentDeleteJobs` value.
pub const MAX_CONCURRENT_DELETE_JOBS_ENV: &str = "KOPIUR_MAX_CONCURRENT_DELETE_JOBS";

/// Fallback (raw, `0`-sentinel) cap when [`MAX_CONCURRENT_DELETE_JOBS_ENV`] is
/// unset: uncapped. See [`MAX_CONCURRENT_DELETE_JOBS_ENV`] for why uncapped is
/// the safe default. [`ControllerArgs::resolve`] turns this sentinel into
/// [`ControllerConfig::max_concurrent_delete_jobs`]`: None`.
pub const DEFAULT_MAX_CONCURRENT_DELETE_JOBS: usize = 0;

/// Cluster-wide cap on concurrently running **pooled mover Jobs** — backups,
/// restores and the source side of either replication — across EVERY
/// repository. The same pool a repository's own
/// `spec.concurrency.maxConcurrentJobs` bounds, one level up.
///
/// **The per-repository CRD field is the primary knob**; this is the
/// cluster-operator's backstop for a node pool that cannot host N movers no
/// matter which repositories they belong to. A run must satisfy BOTH: whichever
/// cap it meets first holds it.
///
/// Restores are ALWAYS admitted and never held by either cap (a recovery in
/// progress must not queue behind routine backups); a running restore still
/// occupies a slot, so it displaces backups rather than adding to them.
///
/// `0` (or unset) means UNCAPPED — the default, and today's behavior. Uncapped
/// costs nothing: with neither cap set the gate performs no Job LIST at all and
/// never touches the admission ledger (`crate::pool::admit_or_park`). Reachable
/// via the chart's top-level
/// `maxConcurrentJobs` value.
pub const MAX_CONCURRENT_JOBS_ENV: &str = "KOPIUR_MAX_CONCURRENT_JOBS";

/// Fallback (raw, `0`-sentinel) cap when [`MAX_CONCURRENT_JOBS_ENV`] is unset:
/// uncapped, i.e. every repository's own `spec.concurrency` is the only bound.
/// [`ControllerArgs::resolve`] turns this sentinel into
/// [`ControllerConfig::max_concurrent_jobs`]`: None`.
pub const DEFAULT_MAX_CONCURRENT_JOBS: usize = 0;

/// Per-controller cap on concurrently running reconciles (the operator runs 8
/// controllers, so the process-wide worst case is 8× this). Unlike
/// [`MAX_CONCURRENT_DELETE_JOBS_ENV`] — where batching is the primary
/// protection and uncapped is the safe default — reconcile concurrency has NO
/// other bound: kube-runtime's default (`0` = unlimited) is what let a
/// post-restart re-list dispatch every object's reconcile simultaneously
/// during an apiserver outage, each attempt pinning sockets against the dead
/// endpoint until the process exhausted its fd table (EMFILE) within seconds.
/// Reachable via the chart's top-level `reconcileConcurrency` value.
pub const RECONCILE_CONCURRENCY_ENV: &str = "KOPIUR_RECONCILE_CONCURRENCY";

/// Fallback (raw, `0`-sentinel) per-controller reconcile cap when
/// [`RECONCILE_CONCURRENCY_ENV`] is unset: BOUNDED at 8. Sized so a re-list
/// clears a few-hundred-object fleet in seconds (reconciles are usually
/// sub-second) while capping in-flight API sockets at ≤64 process-wide — and
/// high enough that the slowest slot-holders (hooks, kopia subprocess ops,
/// both minutes-bounded by their own timeouts) can't starve a whole
/// controller. `0` = unbounded (the pre-fix behavior; not recommended).
/// [`ControllerArgs::resolve`] turns the sentinel into
/// [`ControllerConfig::reconcile_concurrency`]`: None`.
pub const DEFAULT_RECONCILE_CONCURRENCY: u16 = 8;

/// Deadline (seconds) for a `Snapshot` parked on a missing DIRECT source PVC
/// (`SourcePvcAvailable=False`, issue #382): measured from the gate
/// condition's `lastTransitionTime`, after which the backup flips to terminal
/// `Failed` so `failedJobsHistoryLimit` bounds it and a `concurrencyPolicy:
/// Forbid` schedule is released. `0` disables the flip (park indefinitely).
/// Defaults to [`crate::consts::DEFAULT_SOURCE_PVC_DEADLINE`] (30 min).
/// Reachable via the chart's `controller.extraEnv`.
pub const SOURCE_PVC_DEADLINE_ENV: &str = "KOPIUR_SOURCE_PVC_DEADLINE_SECONDS";

/// The OTLP + logging env vars the controller passes through to mover `Job`s,
/// owned by the telemetry crate so the name lists have a single definition.
/// OTLP vars are only forwarded when a collector endpoint is set; the logging
/// vars (`RUST_LOG`, `KOPIUR_LOG_FORMAT`) are forwarded whenever present so a
/// mover inherits the controller's log level and format regardless of OTLP.
pub use kopiur_telemetry::env::{LOG_PASSTHROUGH, OTEL_EXPORTER_OTLP_ENDPOINT, OTLP_PASSTHROUGH};
