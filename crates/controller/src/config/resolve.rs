//! Resolving the raw [`ControllerArgs`] into the [`ControllerConfig`] the rest
//! of the crate consumes, and the [`ConfigError`]s that can stop startup.

use std::net::SocketAddr;

use super::ControllerArgs;
use super::env::*;
use super::types::{LeaderElection, LeaseTimings, PullPolicy, RoleKind, WatchScope};

/// A startup configuration value that parsed as a flag/env but failed
/// cross-field resolution. Structural by definition: the process must fail
/// loudly before any reconciler runs, never guess.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// `KOPIUR_MOVER_ROLE_KIND`/`--mover-role-kind` is not one of the two
    /// values Kubernetes accepts as a RoleBinding `roleRef.kind`.
    #[error(
        "KOPIUR_MOVER_ROLE_KIND='{value}' is invalid; use ClusterRole (cluster-scoped \
         install) or Role (namespaced install); unset it to use the default ClusterRole"
    )]
    InvalidRoleKind {
        /// The raw (unrecognized) value.
        value: String,
    },

    /// `KOPIUR_MOVER_PULL_POLICY`/`--mover-pull-policy` is not one of the
    /// three values Kubernetes accepts as an `imagePullPolicy`.
    #[error(
        "KOPIUR_MOVER_PULL_POLICY='{value}' is invalid; use Always, IfNotPresent or Never; \
         unset it to infer the policy"
    )]
    InvalidPullPolicy {
        /// The raw (unrecognized) value.
        value: String,
    },

    /// `--leader-elect` without a known operator namespace: the election Lease
    /// must live somewhere, and guessing a namespace could split-brain two
    /// replicas onto different Leases.
    #[error(
        "leader election is on but the operator namespace is unknown, so there is nowhere to \
         create the Lease. Fix: set KOPIUR_NAMESPACE (--operator-namespace), or disable leader \
         election"
    )]
    LeaderElectionNeedsNamespace,

    /// A leader-election timing set that could let two replicas both believe
    /// they lead. Rejected at startup rather than discovered during an outage.
    #[error("invalid leader-election timings: {0}")]
    LeaseTimings(String),
}

/// The resolved controller configuration: defaults applied, empty strings
/// filtered, closed value sets parsed to enums. Everything downstream of
/// `main` consumes this — no other code reads the process env for these knobs.
#[derive(Debug, Clone)]
pub struct ControllerConfig {
    /// Image for mover Jobs (defaulted to [`crate::jobs::DEFAULT_MOVER_IMAGE`]).
    pub mover_image: String,
    /// Whether [`mover_image`](Self::mover_image) was explicitly configured —
    /// presence drives the mover Job `imagePullPolicy` inference.
    pub mover_image_overridden: bool,
    /// Explicit `imagePullPolicy` for mover Jobs; `None` → inferred (see
    /// [`effective_mover_pull_policy`]).
    pub mover_pull_policy: Option<PullPolicy>,
    /// `imagePullSecrets` for mover pods (parsed from
    /// [`MOVER_IMAGE_PULL_SECRETS_ENV`]); empty → none rendered.
    pub mover_image_pull_secrets: Vec<k8s_openapi::api::core::v1::LocalObjectReference>,
    /// ServiceAccount for mover Job pods; `None` → `default` SA, no minting.
    pub mover_service_account: Option<String>,
    /// Name of the mover ClusterRole/Role the minted RoleBinding references.
    pub mover_clusterrole: String,
    /// `roleRef.kind` for the minted mover RoleBinding.
    pub mover_role_kind: RoleKind,
    /// The operator's own namespace, when known.
    pub operator_namespace: Option<String>,
    /// Override for the in-process kopia cache base; `None` → the default mount.
    pub kopia_cache_dir: Option<String>,
    /// Bind address for the HTTP server (pre-validated by the parser).
    pub http_addr: SocketAddr,
    /// Tokio worker threads (>= 1).
    pub worker_threads: usize,
    /// Stream cluster-wide list/resync via the WatchList API.
    pub streaming_lists: bool,
    /// Self-managed webhook TLS gate.
    pub webhook_tls_managed: bool,
    /// Webhook serving-cert Secret name (defaulted).
    pub webhook_secret_name: String,
    /// Webhook Service name (defaulted to the secret name).
    pub webhook_service_name: String,
    /// ValidatingWebhookConfiguration name, if configured.
    pub webhook_validating_config: Option<String>,
    /// MutatingWebhookConfiguration name, if configured.
    pub webhook_mutating_config: Option<String>,
    /// Which namespaces to watch (install scope).
    pub watch_scope: WatchScope,
    /// Leader election, when enabled (`--leader-elect`).
    pub leader_election: Option<LeaderElection>,
    /// Cadence (seconds) of the orphaned work-spec ConfigMap sweep; 0 disables.
    pub work_spec_sweep_interval_secs: u64,
    /// Minimum age (seconds) before the sweep may reap a work-spec ConfigMap.
    pub work_spec_sweep_min_age_secs: i64,
    /// Cap on concurrently running Snapshot-delete BATCH mover Jobs, across
    /// every repository. `None` (the default) means UNCAPPED — batching is the
    /// primary protection; this is an opt-in backstop. `Option<NonZeroUsize>`
    /// so "no cap" can't be mistaken for "cap of zero" at any call site.
    pub max_concurrent_delete_jobs: Option<std::num::NonZeroUsize>,
    /// Cluster-wide cap on concurrently running POOLED mover Jobs (backup,
    /// restore, replication-source) across every repository — the backstop
    /// beneath each repository's own `spec.concurrency.maxConcurrentJobs`, which
    /// remains the primary knob. `None` (the default) means UNCAPPED, and an
    /// uncapped install pays nothing: the gate skips its Job LIST entirely when
    /// neither cap is set. Restores are never held by either cap.
    /// `Option<NonZeroUsize>` so "no cap" can't be mistaken for "cap of zero" —
    /// which would mean a cluster that never runs another mover.
    pub max_concurrent_jobs: Option<std::num::NonZeroUsize>,
    /// Per-controller cap on concurrently running reconciles. `None` means
    /// UNBOUNDED (the explicit `0` escape hatch — the pre-fix behavior, not
    /// recommended); the default is BOUNDED at
    /// [`DEFAULT_RECONCILE_CONCURRENCY`]. `Option<NonZeroU16>` so "no cap"
    /// can't be mistaken for "cap of zero" at any call site.
    pub reconcile_concurrency: Option<std::num::NonZeroU16>,
    /// How long a `Snapshot` parked on a missing DIRECT source PVC waits (from
    /// the `SourcePvcAvailable=False` condition's `lastTransitionTime`) before
    /// flipping to terminal `Failed`. `None` = the explicit `0` escape hatch:
    /// park indefinitely, never flip. `Option<Duration>` so "no deadline" can't
    /// be mistaken for "deadline of zero" at any call site.
    pub source_pvc_deadline: Option<std::time::Duration>,
}

impl ControllerArgs {
    /// Resolve the raw flag/env surface into a [`ControllerConfig`]: filter
    /// empty strings (a chart-rendered `""` has always meant "unset"), apply
    /// defaults, parse closed value sets, clamp the worker-thread count.
    pub fn resolve(self) -> Result<ControllerConfig, ConfigError> {
        fn nonempty(v: Option<String>) -> Option<String> {
            v.filter(|s| !s.is_empty())
        }

        let mover_image = nonempty(self.mover_image);
        let mover_image_overridden = mover_image.is_some();
        let mover_pull_policy = nonempty(self.mover_pull_policy)
            .map(|v| v.parse::<PullPolicy>())
            .transpose()?;
        let mover_role_kind = match nonempty(self.mover_role_kind) {
            Some(v) => v.parse::<RoleKind>()?,
            None => DEFAULT_MOVER_ROLE_KIND,
        };
        let mover_clusterrole = if self.mover_clusterrole.is_empty() {
            DEFAULT_MOVER_NAME.to_string()
        } else {
            self.mover_clusterrole
        };
        let webhook_secret_name = nonempty(self.webhook_secret_name)
            .unwrap_or_else(|| DEFAULT_WEBHOOK_SECRET_NAME.to_string());
        let webhook_service_name =
            nonempty(self.webhook_service_name).unwrap_or_else(|| webhook_secret_name.clone());

        let operator_namespace = nonempty(self.operator_namespace);

        // Install scope: --cluster-scope and --namespace are mutually exclusive
        // at parse time (clap `conflicts_with`); with neither (an off-chart
        // run), default to cluster-wide — the pre-flag behavior.
        let watch_scope = match nonempty(self.namespace) {
            Some(ns) => WatchScope::Namespaced(ns),
            None => WatchScope::Cluster,
        };

        // Leader election needs a namespace for its Lease; guessing one could
        // split-brain two replicas onto different Leases, so fail loudly.
        let leader_election = if self.leader_elect {
            let defaults = LeaseTimings::default();
            let secs = |v: Option<u64>, d: std::time::Duration| {
                v.map(std::time::Duration::from_secs).unwrap_or(d)
            };
            let timings = LeaseTimings {
                lease_duration: secs(self.lease_duration_seconds, defaults.lease_duration),
                renew_deadline: secs(self.renew_deadline_seconds, defaults.renew_deadline),
                renew_period: secs(self.renew_period_seconds, defaults.renew_period),
                retry_period: secs(self.retry_period_seconds, defaults.retry_period),
            };
            // Fail at startup, not at the first stalled renew: a set that
            // violates the margin cannot be allowed to run at all.
            timings.validate()?;
            Some(LeaderElection {
                lease_name: nonempty(self.lease_name)
                    .unwrap_or_else(|| DEFAULT_LEASE_NAME.to_string()),
                namespace: operator_namespace
                    .clone()
                    .ok_or(ConfigError::LeaderElectionNeedsNamespace)?,
                timings,
            })
        } else {
            None
        };

        Ok(ControllerConfig {
            mover_image: mover_image
                .unwrap_or_else(|| crate::jobs::DEFAULT_MOVER_IMAGE.to_string()),
            mover_image_overridden,
            mover_pull_policy,
            mover_image_pull_secrets: crate::jobs::parse_image_pull_secrets(
                self.mover_image_pull_secrets.as_deref().unwrap_or_default(),
            ),
            mover_service_account: nonempty(self.mover_service_account),
            mover_clusterrole,
            mover_role_kind,
            operator_namespace,
            kopia_cache_dir: nonempty(self.kopia_cache_dir),
            http_addr: self.http_addr,
            worker_threads: self.worker_threads.max(1),
            streaming_lists: self.streaming_lists,
            webhook_tls_managed: self.webhook_tls_managed,
            webhook_secret_name,
            webhook_service_name,
            webhook_validating_config: nonempty(self.webhook_validating_config),
            webhook_mutating_config: nonempty(self.webhook_mutating_config),
            watch_scope,
            leader_election,
            work_spec_sweep_interval_secs: self.work_spec_sweep_interval_secs,
            work_spec_sweep_min_age_secs: self.work_spec_sweep_min_age_secs.max(0),
            // `0` ⇔ `None` (uncapped) — the whole point of `NonZeroUsize::new`.
            max_concurrent_delete_jobs: std::num::NonZeroUsize::new(
                self.max_concurrent_delete_jobs,
            ),
            // `0` ⇔ `None` (uncapped): the per-repository cap is the only bound.
            max_concurrent_jobs: std::num::NonZeroUsize::new(self.max_concurrent_jobs),
            reconcile_concurrency: std::num::NonZeroU16::new(self.reconcile_concurrency),
            // `0` ⇔ `None` (park indefinitely, never flip to Failed).
            source_pvc_deadline: (self.source_pvc_deadline_seconds > 0)
                .then(|| std::time::Duration::from_secs(self.source_pvc_deadline_seconds)),
        })
    }
}
