//! Mover `Job` + `ConfigMap` construction (ADR §4.10 / §4.11).
//!
//! The controller delegates every long-running kopia operation to a mover
//! `Job`: it writes a `ConfigMap` holding the serialized [`MoverWorkSpec`] and
//! creates a `Job` that mounts it and runs the kopiur-mover image. This module
//! is the **pure builder** — given resolved inputs it produces the two objects
//! with the security-context, `backoffLimit`, and `activeDeadlineSeconds`
//! defaults the ADR mandates (§4.10/§4.11/G16). No `kube::Client`, no IO, so it
//! is unit-tested directly.
//!
//! It lives in the mover crate (next to [`MoverWorkSpec`], the other half of the
//! controller↔mover contract) so non-controller callers — the `kubectl kopiur`
//! plugin's browse-session spawner, external tooling — can build byte-identical
//! mover Jobs without depending on the controller. The controller re-exports it
//! unchanged from `kopiur_controller::jobs`.

/// Default mover image; overridable per deployment via the controller config.
/// `:latest` is deliberately avoided (G15) — callers should pin a digest/tag.
pub const DEFAULT_MOVER_IMAGE: &str = "ghcr.io/home-operations/kopiur-mover:v0.1.0";

/// Path inside the deep-verify mover pod the scratch-restore writes into. Part of
/// the controller↔mover contract: the work-spec `scratch_path`, the Job's scratch
/// `VolumeMount`, and the mover's writability preflight + restore target all
/// reference this single constant so they can never drift (centralize-config).
pub const DEEP_SCRATCH_PATH: &str = "/scratch";
/// Data key the LEGACY per-run work-spec ConfigMaps carried (operator versions
/// that mounted the spec instead of embedding it in the Job env). Still
/// referenced by the controller's orphan sweep, which reaps those leftovers.
pub const WORK_SPEC_FILE: &str = "work-spec.json";
/// Env var carrying the inline work-spec JSON. Sourced from the mover crate's
/// single definition so the controller↔mover contract can't drift.
pub const WORK_SPEC_ENV: &str = crate::env::WORK_SPEC;

/// Escape a literal for a container env `value`, so the kubelet delivers it
/// byte-for-byte.
///
/// Kubernetes expands `$(NAME)` in an env `value` from the variables defined
/// before it, and those include everything `envFrom` loads: here, the
/// repository password and backend keys. The work spec carries user-authored
/// strings (a Snapshot's `description`, tags, kopia arguments), so an unescaped
/// `$(KOPIA_PASSWORD)` in one of them would be replaced with the secret and then
/// written wherever that string goes, such as the Snapshot's status. `$$` is the
/// escape: the kubelet reduces it to one `$` and expands nothing after it.
pub fn escape_env_value(literal: &str) -> String {
    literal.replace('$', "$$")
}
/// Env var naming the ConfigMap the mover writes a bootstrap result into (set
/// only for `BootstrapRepository` Jobs). Single definition shared with the mover.
pub const RESULT_CONFIGMAP_ENV: &str = crate::env::RESULT_CONFIGMAP;

/// Upper bound on the serialized work spec [`build_job`] will embed in the pod
/// env. Linux caps a single `execve` string ("NAME=value") at `MAX_ARG_STRLEN`
/// (128 KiB) — an env var over that makes the container fail at exec time with
/// an inscrutable runtime error, so the builder refuses eagerly with an
/// actionable one instead. Real work specs are ~1 KiB; only a pathological
/// recipe (hundreds of KiB of ignore rules / hooks) can approach this.
pub const MAX_WORK_SPEC_BYTES: usize = 100 * 1024;

/// Why [`build_job`] refused to build. Closed enum with what/why/fix messages
/// so every caller (controller reconcilers, the CLI browse spawner) surfaces
/// the same actionable text.
#[derive(Debug, thiserror::Error)]
pub enum BuildJobError {
    /// The work spec could not be JSON-encoded (never, for the closed types —
    /// but propagated rather than panicked).
    #[error("the work spec could not be JSON-encoded: {0}")]
    Serialize(#[from] serde_json::Error),
    /// The serialized work spec exceeds what a pod env var can carry.
    #[error(
        "the work spec is {bytes} bytes, over the {MAX_WORK_SPEC_BYTES}-byte limit for a pod \
         env var. Fix: trim the policy (ignore rules, hooks, extra args) or the \
         repository's CA bundle, or split the source across policies"
    )]
    TooLarge {
        /// Size of the serialized work spec.
        bytes: usize,
    },
}

/// Built-in `Job.spec.activeDeadlineSeconds` applied by [`build_job`] when a
/// recipe's `failurePolicy.activeDeadlineSeconds` is unset. A generous 48h
/// wall-clock backstop: long enough never to interrupt a legitimate
/// backup/restore/maintenance run, short enough that a Job which can never make
/// progress (e.g. a mover that hangs after its snapshot) is failed and reaped
/// instead of lingering `Active` forever and tripping `KubeJobNotCompleted`
/// (#103). Override per-recipe via `spec.failurePolicy.activeDeadlineSeconds`.
pub const DEFAULT_JOB_ACTIVE_DEADLINE_SECONDS: i64 = 48 * 60 * 60;

/// Defaults for the mover `Job`, sourced from `FailurePolicy` (ADR §4.10, G6).
#[derive(Debug, Clone, Copy)]
pub struct JobLimits {
    /// `Job.spec.backoffLimit`. ADR default of 2 retries when unset.
    pub backoff_limit: i32,
    /// `Job.spec.activeDeadlineSeconds`. `None` = use the built-in
    /// [`DEFAULT_JOB_ACTIVE_DEADLINE_SECONDS`] backstop ([`build_job`] applies
    /// it); `Some` is an explicit per-recipe override.
    pub active_deadline_seconds: Option<i64>,
    /// `Job.spec.ttlSecondsAfterFinished`. `None` (the default) leaves cleanup to
    /// owner-reference GC — correct for one-Job-per-CR runs (backup/restore),
    /// which are reaped when the CR is deleted. Recurring per-slot Jobs
    /// (maintenance) set this so finished Jobs don't accumulate while the owning
    /// CR lives on.
    pub ttl_seconds_after_finished: Option<i64>,
}

impl Default for JobLimits {
    fn default() -> Self {
        JobLimits {
            backoff_limit: 2,
            active_deadline_seconds: None,
            ttl_seconds_after_finished: None,
        }
    }
}

// Doc-link target only (rustdoc resolves intra-doc links in this scope).
#[cfg(doc)]
use crate::workspec::MoverWorkSpec;

mod build;
mod creds;
mod inputs;
mod placement;
mod pull_secrets;
mod secret_env;
mod volumes;

pub use build::{build_job, build_result_config_map, owner_ref};
pub use creds::{CredsEnvFrom, creds_password_env, repo_creds};
pub use inputs::MoverJobInputs;
pub use placement::{HOSTNAME_LABEL, NODE_NAME_FIELD, NodePin, pin_affinity, pin_affinity_to_node};
pub use pull_secrets::{
    image_pull_secret_refs, image_pull_secrets_field, parse_image_pull_secret_names,
    parse_image_pull_secrets,
};
pub use secret_env::secret_key_env;
pub use volumes::{CacheVolume, MountSource, VolumeMountSpec};

#[cfg(test)]
mod tests;
