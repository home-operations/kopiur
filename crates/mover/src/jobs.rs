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

use std::collections::BTreeMap;

use crate::workspec::MoverWorkSpec;
use k8s_openapi::api::batch::v1::{Job, JobSpec};
use k8s_openapi::api::core::v1::{
    Affinity, ConfigMap, Container, EmptyDirVolumeSource, EnvFromSource, EphemeralVolumeSource,
    LocalObjectReference, NFSVolumeSource, NodeAffinity, NodeSelector, NodeSelectorRequirement,
    NodeSelectorTerm, PersistentVolumeClaimSpec, PersistentVolumeClaimTemplate,
    PersistentVolumeClaimVolumeSource, PodSecurityContext, PodSpec, PodTemplateSpec,
    ResourceRequirements, SecretEnvSource, SecurityContext, Toleration, Volume, VolumeMount,
    VolumeResourceRequirements,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, OwnerReference};

use kopiur_api::consts::API_VERSION;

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
         env var. Fix: trim the policy (ignore rules, hooks, extra args) or split the source \
         across policies"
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

/// Where a mover-pod volume's data comes from. Mirrors `api::backend::RepoVolume`
/// / a backup source: a PVC by name, or an inline NFS export. A new variant must
/// be handled in [`build_job`]'s volume construction before it compiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountSource {
    /// A `PersistentVolumeClaim` in the mover's namespace.
    Pvc {
        /// Name of the `PersistentVolumeClaim` to mount.
        claim_name: String,
    },
    /// An inline NFS export, mounted with no PVC.
    Nfs {
        /// NFS server hostname or IP.
        server: String,
        /// Exported path on the NFS server.
        path: String,
    },
}

/// How the mover's writable kopia cache volume is provisioned (ADR §3.1). A new
/// variant must be handled in [`build_job`]'s cache-volume construction before it
/// compiles. `Default` = [`CacheVolume::EmptyDir`], the historical behavior.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CacheVolume {
    /// Ephemeral and unsized: an `emptyDir` (the default; what an unset cache yields).
    #[default]
    EmptyDir,
    /// Ephemeral and sized: an inline generic ephemeral volume — a PVC bound to the
    /// pod's lifetime, auto-provisioned and auto-GC'd, honoring `capacity` (+ optional
    /// `storage_class`). Fresh each run.
    Ephemeral {
        /// PVC size (e.g. `10Gi`).
        capacity: String,
        /// StorageClass; `None` uses the cluster default.
        storage_class: Option<String>,
    },
    /// Persistent: a controller-owned PVC reused across runs (a warm kopia cache).
    /// The controller provisions/owns it; here we only mount it by name.
    Pvc {
        /// Name of the cache PVC to mount.
        claim_name: String,
    },
}

/// One credential `Secret` exposed to the mover as `envFrom`, optionally under an
/// env-var name `prefix`.
///
/// Almost every mover talks to a single backend and loads its Secret(s) verbatim
/// (`prefix: None`) — kopia reads the plain names (`KOPIA_PASSWORD`, `AWS_*`, …).
/// The replication mover is the exception: it touches two backends in one pod, so
/// the **destination** Secret is delivered under [`kopiur_api::creds::DEST_ENV_PREFIX`]
/// (`envFrom.prefix`) to keep its keys from colliding with the source's identically
/// named ones (issue #200); the mover remaps the prefixed copies onto the plain
/// names only for the `sync-to` subprocess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredsEnvFrom {
    /// Name of the credential `Secret` (must reside in the Job's namespace).
    pub name: String,
    /// Env-var name prefix applied to every key (`envFrom.prefix`); `None` = verbatim.
    pub prefix: Option<String>,
    /// The key in this Secret holding the repository password, when it is not
    /// already `KOPIA_PASSWORD`. `envFrom` cannot rename a key, so the pod also
    /// gets an explicit `KOPIA_PASSWORD` env var read from this key (#725).
    pub password_key: Option<String>,
}

impl CredsEnvFrom {
    /// A Secret loaded verbatim (no prefix) — the single-backend default.
    pub fn plain(name: impl Into<String>) -> Self {
        CredsEnvFrom {
            name: name.into(),
            prefix: None,
            password_key: None,
        }
    }

    /// A Secret whose keys are exposed under `prefix` (the replication destination).
    pub fn prefixed(name: impl Into<String>, prefix: impl Into<String>) -> Self {
        CredsEnvFrom {
            name: name.into(),
            prefix: Some(prefix.into()),
            password_key: None,
        }
    }

    /// Mark this Secret as holding the repository password under `key`, a key
    /// other than `KOPIA_PASSWORD` (pass
    /// [`kopiur_api::creds::remapped_password_key`]). `None` changes nothing.
    pub fn with_password_key(mut self, key: Option<&str>) -> Self {
        self.password_key = key.map(str::to_string);
        self
    }

    /// The explicit `KOPIA_PASSWORD` env var for a password stored under a
    /// custom key: a `valueFrom.secretKeyRef`, so the plaintext never rides the
    /// pod spec. `None` when `envFrom` already delivers it. Carries the same
    /// prefix `envFrom` applies to this Secret's other keys.
    pub fn password_env(&self) -> Option<k8s_openapi::api::core::v1::EnvVar> {
        use k8s_openapi::api::core::v1::{EnvVar, EnvVarSource, SecretKeySelector};
        let key = self.password_key.as_ref()?;
        Some(EnvVar {
            name: format!(
                "{}{}",
                self.prefix.as_deref().unwrap_or_default(),
                kopiur_api::creds::KOPIA_PASSWORD_ENV
            ),
            value: None,
            value_from: Some(EnvVarSource {
                secret_key_ref: Some(SecretKeySelector {
                    name: self.name.clone(),
                    key: key.clone(),
                    optional: Some(false),
                }),
                ..Default::default()
            }),
        })
    }
}

/// A repository's credential Secrets as **verbatim** (unprefixed) `envFrom`
/// entries, for any pod that runs kopia against it (mover Job, web-UI server,
/// browse session).
///
/// `names` is the password-first list
/// ([`kopiur_api::creds::mover_creds_secret_refs`] order) under the names the
/// pod loads — a projected or mirrored copy's name where one is in use; copies
/// keep the source's keys. When `encryption.passwordSecretRef.key` is not
/// `KOPIA_PASSWORD`, the first entry carries the key so the pod maps it onto
/// `KOPIA_PASSWORD` (#725). Taking the encryption block, not a bare name list,
/// is what keeps a new caller from dropping the key again.
pub fn repo_creds(
    names: impl IntoIterator<Item = String>,
    encryption: &kopiur_api::common::Encryption,
) -> Vec<CredsEnvFrom> {
    let password_key = kopiur_api::creds::remapped_password_key(encryption);
    names
        .into_iter()
        .enumerate()
        .map(|(idx, name)| {
            let creds = CredsEnvFrom::plain(name);
            if idx == 0 {
                creds.with_password_key(password_key)
            } else {
                creds
            }
        })
        .collect()
}

/// The explicit password env vars a pod loading `creds` needs
/// ([`CredsEnvFrom::password_env`]). A container's `env` wins over its
/// `envFrom`, so these also override a stray `KOPIA_PASSWORD` key in a Secret
/// whose configured password key is something else.
pub fn creds_password_env(creds: &[CredsEnvFrom]) -> Vec<k8s_openapi::api::core::v1::EnvVar> {
    creds
        .iter()
        .filter_map(CredsEnvFrom::password_env)
        .collect()
}

/// A volume mounted into the mover pod at a path, from either a PVC or NFS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeMountSpec {
    /// What backs the volume.
    pub source: MountSource,
    /// Absolute mount path inside the mover container.
    pub mount_path: String,
    /// Whether the mount is read-only. Drives BOTH the volume source's `readOnly` and the
    /// container `volumeMount`'s — the kubelet needs both to be false before it will apply
    /// `fsGroup`. Snapshot sources default to read-only (`Source::readOnly`).
    pub read_only: bool,
}

impl VolumeMountSpec {
    /// A PVC-backed mount.
    pub fn pvc(
        claim_name: impl Into<String>,
        mount_path: impl Into<String>,
        read_only: bool,
    ) -> Self {
        VolumeMountSpec {
            source: MountSource::Pvc {
                claim_name: claim_name.into(),
            },
            mount_path: mount_path.into(),
            read_only,
        }
    }

    /// An inline-NFS-backed mount.
    pub fn nfs(
        server: impl Into<String>,
        path: impl Into<String>,
        mount_path: impl Into<String>,
        read_only: bool,
    ) -> Self {
        VolumeMountSpec {
            source: MountSource::Nfs {
                server: server.into(),
                path: path.into(),
            },
            mount_path: mount_path.into(),
            read_only,
        }
    }

    /// Build the k8s `Volume` (named `name`) for this mount's source.
    fn to_volume(&self, name: &str) -> Volume {
        match &self.source {
            MountSource::Pvc { claim_name } => Volume {
                name: name.to_string(),
                persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                    claim_name: claim_name.clone(),
                    read_only: Some(self.read_only),
                }),
                ..Default::default()
            },
            MountSource::Nfs { server, path } => Volume {
                name: name.to_string(),
                nfs: Some(NFSVolumeSource {
                    server: server.clone(),
                    path: path.clone(),
                    read_only: Some(self.read_only),
                }),
                ..Default::default()
            },
        }
    }

    /// Build the k8s `VolumeMount` (named `name`) for this mount.
    fn to_volume_mount(&self, name: &str) -> VolumeMount {
        VolumeMount {
            name: name.to_string(),
            mount_path: self.mount_path.clone(),
            read_only: Some(self.read_only),
            ..Default::default()
        }
    }
}

/// All inputs needed to build a mover run's `ConfigMap` + `Job`.
pub struct MoverJobInputs<'a> {
    /// Base name for both objects (e.g. the `Snapshot` CR name).
    pub name: &'a str,
    /// Namespace both objects live in.
    pub namespace: &'a str,
    /// The owning CR's `OwnerReference` (so GC reaps both with the CR, §4.10).
    pub owner: OwnerReference,
    /// Resolved work spec (identity already pinned, repo connect concrete).
    pub work_spec: &'a MoverWorkSpec,
    /// Container image for the mover.
    pub image: &'a str,
    /// Image pull policy (e.g. `IfNotPresent` for a locally-loaded e2e image).
    /// `None` lets Kubernetes default it.
    pub image_pull_policy: Option<&'a str>,
    /// `imagePullSecrets` for the mover pod — the NAMES of registry Secrets
    /// (the chart's merged `global.imagePullSecrets` + `imagePullSecrets`,
    /// parsed by [`parse_image_pull_secrets`]). They resolve in the POD's
    /// namespace, so each Secret must exist wherever the mover runs; kopiur
    /// never copies them. Empty renders no `imagePullSecrets` at all, keeping
    /// the Job byte-identical for installs without a private registry.
    pub image_pull_secrets: &'a [LocalObjectReference],
    /// Job retry/deadline limits.
    pub limits: JobLimits,
    /// Resolved resource requests/limits for the mover container (after the
    /// `moverDefaults ⊂ recipe` merge).
    pub resources: Option<ResourceRequirements>,
    /// The **fully-resolved** container security context the caller computed via
    /// [`kopiur_api::common::resolve_mover`] (`hardened ⊂ moverDefaults ⊂ recipe`,
    /// ADR-0004 §2). Always present — `build_job` applies it verbatim; the merge and
    /// the privileged-mover gate already ran upstream.
    pub security_context: SecurityContext,
    /// Resolved pod-level security context for the mover pod (notably `fsGroup`, so an
    /// unprivileged mover can write a freshly-provisioned restore volume). `None`
    /// leaves the pod without a pod-level securityContext.
    pub pod_security_context: Option<PodSecurityContext>,
    /// Pod `nodeSelector` from `moverDefaults` (ADR-0004 §1). `None` leaves it unset.
    pub node_selector: Option<BTreeMap<String, String>>,
    /// Pod tolerations from `moverDefaults`. `None` leaves them unset.
    pub tolerations: Option<Vec<Toleration>>,
    /// Pod affinity from `moverDefaults`. `None` leaves it unset.
    pub affinity: Option<Affinity>,
    /// Extra labels applied to both objects (origin/config/snapshot keys).
    pub labels: BTreeMap<String, String>,
    /// User-supplied extra labels from the repository's `moverDefaults.podLabels`
    /// (`kopiur_api::common::ResolvedMover::pod_labels`), applied to the pod
    /// template AND the `Job` — the Job so `kubectl get jobs -l ...` and any
    /// Job-level controller (Kueue) can select them, the pod so
    /// `NetworkPolicy`/monitoring selectors match the thing that actually runs.
    ///
    /// Merged UNDERNEATH [`Self::labels`]/`managed-by`: a kopiur-managed key
    /// always wins, so a user value can never break the selectors the controller
    /// counts and reaps by. (Admission also rejects the reserved keys outright;
    /// this is the defense-in-depth backstop for a stored/skew CR.)
    ///
    /// `None`/empty leaves both label sets byte-identical to what they were
    /// before this field existed.
    pub pod_labels: Option<BTreeMap<String, String>>,
    /// User-supplied annotations from the repository's
    /// `moverDefaults.podAnnotations`
    /// (`kopiur_api::common::ResolvedMover::pod_annotations`), applied to the
    /// **pod template only** — never mirrored onto the `Job`.
    ///
    /// Pod-only is the whole point: the common case is a sidecar-injection
    /// opt-out (`sidecar.istio.io/inject: "false"`), which only means anything
    /// on the pod a mesh webhook actually sees, and an injected sidecar that
    /// never exits keeps a batch Job running forever. The `Job`'s own
    /// annotations remain exactly [`Self::annotations`].
    ///
    /// `None`/empty leaves the pod template's `annotations` UNSET (not
    /// `Some({})`), so the rendered Job is byte-identical to before.
    pub pod_annotations: Option<BTreeMap<String, String>>,
    /// The source volume to back up (PVC or inline NFS), mounted at the snapshot source
    /// path (Snapshot ops) — read-only unless the recipe sets `source.readOnly: false`.
    /// `None` for restore / delete ops.
    pub source_volume: Option<VolumeMountSpec>,
    /// The repo volume for the filesystem backend (PVC or inline NFS), mounted
    /// read-write at the repo path so kopia can write the repository. `None` for
    /// object-store backends and bare-path filesystem repos.
    pub repo_volume: Option<VolumeMountSpec>,
    /// Names of `Secret`s whose keys are exposed as env vars to the mover
    /// (`KOPIA_PASSWORD` from the encryption secret, plus backend credentials
    /// like `AWS_*` from the backend `auth.secretRef`). Each distinct secret
    /// becomes one `envFrom` entry (optionally prefixed — see [`CredsEnvFrom`]);
    /// callers dedupe by `(name, prefix)`, so the common single-secret case
    /// collapses to one while a Secret referenced both plain and prefixed (a
    /// replication source+destination sharing one Secret) stays as two entries.
    /// Credentials NEVER come from the work-spec ConfigMap (§4.10/§4.11). Empty
    /// only in tests / filesystem repos.
    pub creds_secrets: Vec<CredsEnvFrom>,
    /// Name of the ConfigMap the mover writes its bootstrap result into (set only
    /// for `BootstrapRepository` runs; `None` for backup/restore/delete).
    pub result_configmap: Option<&'a str>,
    /// ServiceAccount the mover pod runs as. The mover PATCHes the owning
    /// Snapshot/Restore `.status`, so it needs an SA bound to the operator's
    /// status-patch rules. `None` falls back to the namespace `default` SA
    /// (which generally cannot patch `*/status`), so the controller should
    /// always supply one in a real deployment.
    pub service_account: Option<&'a str>,
    /// Extra environment passed through to the mover container: the
    /// `OTEL_EXPORTER_OTLP_*` config (when a collector is set) plus the logging
    /// vars (`RUST_LOG`, `KOPIUR_LOG_FORMAT`) so the mover inherits the
    /// controller's level/format. `(name, value)` pairs; may be empty.
    pub passthrough_env: Vec<(String, String)>,
    /// Extra fully-formed env vars (literal or `valueFrom`) rendered after the
    /// fixed work-spec/cache/config envs. Exists for env that CANNOT be a plain
    /// `(name, value)` pair: the snapshot-replication mover's destination
    /// repository password arrives as `KOPIUR_DEST_KOPIA_PASSWORD` via
    /// `valueFrom.secretKeyRef` (the resolved — possibly projected — Secret
    /// name + key), so the plaintext never rides the Job spec. Empty for every
    /// other mover.
    pub extra_env: Vec<k8s_openapi::api::core::v1::EnvVar>,
    /// Extra annotations on the `Job` metadata (e.g. the maintenance scheduled
    /// slot — an RFC3339 timestamp, which is not a valid *label* value). Usually
    /// empty for backup/restore/bootstrap.
    pub annotations: BTreeMap<String, String>,
    /// How the writable kopia cache volume is provisioned (`emptyDir`, a sized
    /// generic ephemeral volume, or a persistent PVC). Resolved from the
    /// repository's `cacheDefaults` overlaid by the run's `mover.cache` (ADR §3.1).
    pub cache_volume: CacheVolume,
    /// Writable scratch volume for the deep-verify scratch-restore, mounted
    /// read-write at [`DEEP_SCRATCH_PATH`]. `Some` only for deep-verify runs
    /// (`None` for every other mover op). Resolved from `verification.deep`'s
    /// `capacity`/`storageClassName`: `EmptyDir` when unsized, a sized generic
    /// ephemeral volume (a fresh PVC, auto-GC'd with the pod) when `capacity` is
    /// set. Never `Pvc` — scratch must be fresh each run and is discarded. The
    /// non-root mover can write it via the pod's `fsGroup` (an emptyDir like the
    /// kopia cache is already writable; a fresh PVC is group-chowned on mount).
    pub scratch_volume: Option<CacheVolume>,
    /// Exec command for a container `readinessProbe` (e.g.
    /// `["/usr/local/bin/kopiur-mover", "ready"]` for a browse-session pod whose
    /// caller waits for the read-only connect before exec'ing into it). `None`
    /// (every operator-driven mover) renders no probe — a batch mover is "done",
    /// never "ready".
    pub readiness_exec: Option<Vec<String>>,
}

/// The caller-supplied labels with `app.kubernetes.io/managed-by=kopiur` always
/// injected (ADR-0005 §14(c)): every mover Job / work-spec ConfigMap / pod is then
/// recognized as kopiur-managed by Argo/Flux. A caller-set `managed-by` is not
/// overridden (it would already be `kopiur`).
fn managed_labels(inputs: &MoverJobInputs<'_>) -> BTreeMap<String, String> {
    let mut labels = inputs.labels.clone();
    labels
        .entry(kopiur_api::consts::MANAGED_BY_LABEL.to_string())
        .or_insert_with(|| kopiur_api::consts::MANAGED_BY_VALUE.to_string());
    labels
}

/// [`managed_labels`] laid over the user's `moverDefaults.podLabels`
/// ([`MoverJobInputs::pod_labels`]) — the label set the mover **`Job` and its
/// pod template** both carry.
///
/// Order is the invariant: the user map is the BASE and the kopiur-managed keys
/// are `insert`ed on top, so a `podLabels` entry that collides with a key kopiur
/// owns (`app.kubernetes.io/managed-by`, the origin/config/op/pool keys) is
/// overwritten rather than winning. The controller counts, LISTs and reaps by
/// those selectors; letting a user value through would make a mover invisible to
/// its own reconciler.
///
/// The `Job` gets them as well as the pod so Job-level machinery — a Kueue
/// `queue-name`, a `kubectl get jobs -l team=platform` — works without reaching
/// through to pods. (Annotations are pod-only; see
/// [`MoverJobInputs::pod_annotations`].)
///
/// No `podLabels` ⇒ exactly [`managed_labels`], byte for byte.
fn job_and_pod_labels(inputs: &MoverJobInputs<'_>) -> BTreeMap<String, String> {
    let mut labels = inputs.pod_labels.clone().unwrap_or_default();
    labels.extend(managed_labels(inputs));
    labels
}

/// Build the RESULT `ConfigMap` for a bootstrap/probe run — the out-of-band
/// channel the mover PATCHes `result.json` into (see
/// [`crate::bootstrap::RESULT_CONFIGMAP_KEY`]) and the controller reads back
/// AFTER the Job may already be TTL-reaped. Created empty: the work spec
/// itself rides the Job env ([`WORK_SPEC_ENV`]), so this exists only for the
/// flows that need data to OUTLIVE the Job. Deliberately carries no
/// `work-spec.json` key — that key is what the orphan sweep targets.
pub fn build_result_config_map(inputs: &MoverJobInputs<'_>) -> ConfigMap {
    ConfigMap {
        metadata: ObjectMeta {
            name: Some(inputs.name.to_string()),
            namespace: Some(inputs.namespace.to_string()),
            labels: Some(managed_labels(inputs)),
            owner_references: Some(vec![inputs.owner.clone()]),
            ..Default::default()
        },
        data: None,
        ..Default::default()
    }
}

/// The `Volume` source (the `name` is set by the caller) for the mover's kopia
/// cache, per the resolved [`CacheVolume`]. Exhaustive `match` so a new variant
/// must be handled before it compiles.
fn cache_volume_source(cache: &CacheVolume) -> Volume {
    match cache {
        CacheVolume::EmptyDir => Volume {
            empty_dir: Some(EmptyDirVolumeSource::default()),
            ..Default::default()
        },
        CacheVolume::Ephemeral {
            capacity,
            storage_class,
        } => Volume {
            ephemeral: Some(EphemeralVolumeSource {
                volume_claim_template: Some(PersistentVolumeClaimTemplate {
                    metadata: None,
                    spec: PersistentVolumeClaimSpec {
                        access_modes: Some(vec!["ReadWriteOnce".to_string()]),
                        resources: Some(VolumeResourceRequirements {
                            requests: Some(BTreeMap::from([(
                                "storage".to_string(),
                                Quantity(capacity.clone()),
                            )])),
                            limits: None,
                        }),
                        storage_class_name: storage_class.clone(),
                        ..Default::default()
                    },
                }),
            }),
            ..Default::default()
        },
        CacheVolume::Pvc { claim_name } => Volume {
            persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                claim_name: claim_name.clone(),
                read_only: Some(false),
            }),
            ..Default::default()
        },
    }
}

/// Build the mover `Job` that carries the serialized work spec INLINE in its
/// pod env ([`WORK_SPEC_ENV`]) and runs the kopiur-mover image.
/// `restartPolicy: Never`; backoff/deadline from limits.
///
/// Embedding the spec in the Job — instead of a sidecar ConfigMap — means a
/// run is exactly ONE Kubernetes object whose `ttlSecondsAfterFinished` cleans
/// up everything, structurally eliminating the per-run ConfigMap leak (#224);
/// it is also immutable after spawn (pod templates can't be edited) and shows
/// the full controller→mover contract in one `kubectl get job -o yaml`.
/// Refuses a spec over [`MAX_WORK_SPEC_BYTES`] with an actionable error.
pub fn build_job(inputs: &MoverJobInputs<'_>) -> Result<Job, BuildJobError> {
    let work_spec_json = serde_json::to_string(inputs.work_spec)?;
    if work_spec_json.len() > MAX_WORK_SPEC_BYTES {
        return Err(BuildJobError::TooLarge {
            bytes: work_spec_json.len(),
        });
    }

    // The container security context is fully resolved upstream (hardened ⊂
    // moverDefaults ⊂ recipe, ADR-0004 §2); apply it verbatim.
    let sec_ctx = inputs.security_context.clone();

    // Volumes + mounts: the source PVC (read-only, for Snapshot) and the repo
    // PVC (read-write, filesystem backend); the work spec needs none (env).
    let mut volumes = vec![];
    let mut volume_mounts = vec![];

    // Writable cache/logs/config for kopia. kopia defaults these under $HOME,
    // which is /nonexistent on distroless:nonroot; without this volume (and the
    // KOPIA_* env below) every mover kopia call fails to create its cache. Mount
    // path is the shared default kopiur_kopia::env::DEFAULT_CACHE_DIR. The volume's
    // shape is resolved from the run's effective cache config (ADR §3.1) — match
    // exhaustively so a new `CacheVolume` variant must be handled here.
    //
    // kopia's config file and the staged credential files hold backend
    // credentials in plain text, so they always live on a pod-local emptyDir. A
    // sized cache volume is a second mount that holds the kopia cache only
    // (see kopiur_kopia::env::CACHE_VOLUME_DIR).
    let cache_root = match &inputs.cache_volume {
        CacheVolume::EmptyDir => {
            volumes.push(Volume {
                name: "kopia-cache".to_string(),
                ..cache_volume_source(&inputs.cache_volume)
            });
            volume_mounts.push(VolumeMount {
                name: "kopia-cache".to_string(),
                mount_path: kopiur_kopia::env::DEFAULT_CACHE_DIR.to_string(),
                ..Default::default()
            });
            kopiur_kopia::env::DEFAULT_CACHE_DIR
        }
        CacheVolume::Ephemeral { .. } | CacheVolume::Pvc { .. } => {
            volumes.push(Volume {
                name: "kopia-state".to_string(),
                ..cache_volume_source(&CacheVolume::EmptyDir)
            });
            volume_mounts.push(VolumeMount {
                name: "kopia-state".to_string(),
                mount_path: kopiur_kopia::env::DEFAULT_CACHE_DIR.to_string(),
                ..Default::default()
            });
            volumes.push(Volume {
                name: "kopia-cache".to_string(),
                ..cache_volume_source(&inputs.cache_volume)
            });
            volume_mounts.push(VolumeMount {
                name: "kopia-cache".to_string(),
                mount_path: kopiur_kopia::env::CACHE_VOLUME_DIR.to_string(),
                ..Default::default()
            });
            kopiur_kopia::env::CACHE_VOLUME_DIR
        }
    };

    // Deep-verify scratch: a writable volume at DEEP_SCRATCH_PATH the scratch-restore
    // writes into. Without it, kopia's `mkdir /scratch` under root-owned `/` is denied
    // for the non-root mover. Same renderer as the kopia cache (exhaustive match on
    // CacheVolume), so a new variant must be handled in one place before it compiles.
    if let Some(scratch) = &inputs.scratch_volume {
        volumes.push(Volume {
            name: "scratch".to_string(),
            ..cache_volume_source(scratch)
        });
        volume_mounts.push(VolumeMount {
            name: "scratch".to_string(),
            mount_path: DEEP_SCRATCH_PATH.to_string(),
            read_only: Some(false),
            ..Default::default()
        });
    }

    if let Some(src) = &inputs.source_volume {
        volumes.push(src.to_volume("source"));
        volume_mounts.push(src.to_volume_mount("source"));
    }
    if let Some(repo) = &inputs.repo_volume {
        volumes.push(repo.to_volume("repo"));
        volume_mounts.push(repo.to_volume_mount("repo"));
    }

    // Credentials (KOPIA_PASSWORD + backend creds) come from Secret(s) as env,
    // never from the ConfigMap. One `envFrom` per distinct secret so an
    // object-store repo whose password and backend keys live in separate Secrets
    // both reach the mover.
    let env_from: Option<Vec<EnvFromSource>> = if inputs.creds_secrets.is_empty() {
        None
    } else {
        Some(
            inputs
                .creds_secrets
                .iter()
                .map(|c| EnvFromSource {
                    prefix: c.prefix.clone(),
                    secret_ref: Some(SecretEnvSource {
                        name: c.name.clone(),
                        optional: Some(false),
                    }),
                    ..Default::default()
                })
                .collect(),
        )
    };

    // Inline work-spec env, plus any passthrough (OTLP + RUST_LOG/KOPIUR_LOG_FORMAT)
    // so the mover exports to the same collector and logs at the same level/format
    // as the controller.
    let base = kopiur_kopia::env::DEFAULT_CACHE_DIR;
    let mut env = vec![
        k8s_openapi::api::core::v1::EnvVar {
            name: WORK_SPEC_ENV.to_string(),
            value: Some(escape_env_value(&work_spec_json)),
            value_from: None,
        },
        // Redirect kopia's cache/logs/config onto the writable volumes mounted
        // above (one mover pod = one op, so a fixed config path is safe). The
        // cache goes to the sized volume when there is one. Logs and the config
        // always stay on the pod-local emptyDir.
        k8s_openapi::api::core::v1::EnvVar {
            name: kopiur_kopia::env::CACHE_DIRECTORY_ENV.to_string(),
            value: Some(format!("{cache_root}/cache")),
            value_from: None,
        },
        k8s_openapi::api::core::v1::EnvVar {
            name: kopiur_kopia::env::LOG_DIR_ENV.to_string(),
            value: Some(format!("{base}/logs")),
            value_from: None,
        },
        k8s_openapi::api::core::v1::EnvVar {
            name: kopiur_kopia::env::CONFIG_PATH_ENV.to_string(),
            value: Some(format!("{base}/repository.config")),
            value_from: None,
        },
    ];
    if let Some(cm) = inputs.result_configmap {
        env.push(k8s_openapi::api::core::v1::EnvVar {
            name: RESULT_CONFIGMAP_ENV.to_string(),
            value: Some(cm.to_string()),
            value_from: None,
        });
    }
    // A repository password stored under a custom Secret key: `envFrom` cannot
    // rename it, so map it onto `KOPIA_PASSWORD` explicitly (#725).
    env.extend(creds_password_env(&inputs.creds_secrets));
    // Caller-supplied extra env (e.g. a `valueFrom.secretKeyRef` the plain
    // passthrough pairs cannot express) lands after the fixed set, before the
    // observability passthrough.
    env.extend(inputs.extra_env.iter().cloned());
    env.extend(
        inputs
            .passthrough_env
            .iter()
            .map(|(k, v)| k8s_openapi::api::core::v1::EnvVar {
                name: k.clone(),
                value: Some(v.clone()),
                value_from: None,
            }),
    );

    // Session pods (browse) expose readiness so the CLI can wait for the
    // read-only connect before exec'ing; 2s × 60 bounds the wait at ~2 minutes
    // (cold object-store connects are seconds; a stuck connect fails the pod
    // via backoffLimit/activeDeadline, not the probe).
    let readiness_probe =
        inputs
            .readiness_exec
            .as_ref()
            .map(|command| k8s_openapi::api::core::v1::Probe {
                exec: Some(k8s_openapi::api::core::v1::ExecAction {
                    command: Some(command.clone()),
                }),
                period_seconds: Some(2),
                failure_threshold: Some(60),
                ..Default::default()
            });

    let container = Container {
        name: "mover".to_string(),
        image: Some(inputs.image.to_string()),
        image_pull_policy: inputs.image_pull_policy.map(str::to_string),
        env: Some(env),
        env_from,
        volume_mounts: Some(volume_mounts),
        resources: inputs.resources.clone(),
        security_context: Some(sec_ctx),
        readiness_probe,
        ..Default::default()
    };

    let pod_spec = PodSpec {
        restart_policy: Some("Never".to_string()),
        containers: vec![container],
        volumes: Some(volumes),
        service_account_name: inputs.service_account.map(str::to_string),
        image_pull_secrets: image_pull_secrets_field(inputs.image_pull_secrets),
        // Pod-level securityContext (e.g. fsGroup) so an unprivileged mover can write
        // a freshly-provisioned restore volume. `None` leaves the pod spec minimal.
        security_context: inputs.pod_security_context.clone(),
        // Pod placement from the repository's moverDefaults (ADR-0004 §1).
        node_selector: inputs.node_selector.clone(),
        tolerations: inputs.tolerations.clone(),
        affinity: inputs.affinity.clone(),
        ..Default::default()
    };

    Ok(Job {
        metadata: ObjectMeta {
            name: Some(inputs.name.to_string()),
            namespace: Some(inputs.namespace.to_string()),
            // moverDefaults.podLabels ride the Job too (selector ergonomics);
            // podAnnotations deliberately do NOT — the Job keeps exactly the
            // caller's own annotations.
            labels: Some(job_and_pod_labels(inputs)),
            annotations: (!inputs.annotations.is_empty()).then(|| inputs.annotations.clone()),
            owner_references: Some(vec![inputs.owner.clone()]),
            ..Default::default()
        },
        spec: Some(JobSpec {
            backoff_limit: Some(inputs.limits.backoff_limit),
            // Unset → the built-in 48h backstop so a Job can never linger Active
            // indefinitely (#103); an explicit recipe value passes through.
            active_deadline_seconds: Some(
                inputs
                    .limits
                    .active_deadline_seconds
                    .unwrap_or(DEFAULT_JOB_ACTIVE_DEADLINE_SECONDS),
            ),
            ttl_seconds_after_finished: inputs.limits.ttl_seconds_after_finished.map(|t| t as i32),
            template: PodTemplateSpec {
                metadata: Some(ObjectMeta {
                    labels: Some(job_and_pod_labels(inputs)),
                    // moverDefaults.podAnnotations land HERE and nowhere else:
                    // a mesh/injection webhook only reads the pod. Absent or
                    // empty stays UNSET (not `Some({})`) so a Job built without
                    // podAnnotations serializes byte-identically to before.
                    annotations: inputs
                        .pod_annotations
                        .as_ref()
                        .filter(|a| !a.is_empty())
                        .cloned(),
                    ..Default::default()
                }),
                spec: Some(pod_spec),
            },
            ..Default::default()
        }),
        status: None,
    })
}

/// Parse a comma-separated list of registry Secret NAMES (the value of the
/// controller's/console's `KOPIUR_MOVER_IMAGE_PULL_SECRETS`) into pod
/// `imagePullSecrets` references: entries are trimmed, empties dropped, and
/// duplicates removed keeping the first occurrence's order. `"a, ,b,a"` →
/// `[a, b]`; `""` → `[]`.
pub fn parse_image_pull_secrets(raw: &str) -> Vec<LocalObjectReference> {
    image_pull_secret_refs(&parse_image_pull_secret_names(raw))
}

/// [`parse_image_pull_secrets`] as bare names, for callers whose config types
/// keep `Eq` (k8s-openapi's `LocalObjectReference` is `PartialEq` only).
pub fn parse_image_pull_secret_names(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in raw.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        if !out.iter().any(|seen| seen == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// Secret names → pod `imagePullSecrets` references, order preserved.
pub fn image_pull_secret_refs(names: &[String]) -> Vec<LocalObjectReference> {
    names
        .iter()
        .map(|name| LocalObjectReference { name: name.clone() })
        .collect()
}

/// The pod-spec `imagePullSecrets` value: `None` when there are none, so a pod
/// without a private registry renders exactly as it did before the field was
/// wired (no `imagePullSecrets: []`). Shared by the mover Job and the kopia
/// server Deployment.
pub fn image_pull_secrets_field(
    secrets: &[LocalObjectReference],
) -> Option<Vec<LocalObjectReference>> {
    (!secrets.is_empty()).then(|| secrets.to_vec())
}

/// The well-known node label carrying a node's hostname — the topology key a
/// mover is pinned to so it co-locates with the node an RWO PVC is attached to.
pub const HOSTNAME_LABEL: &str = "kubernetes.io/hostname";

/// Merge a **hard** `kubernetes.io/hostname == node` constraint into `existing`
/// affinity, pinning a mover pod to the node a `ReadWriteOnce` source/destination
/// PVC is attached to (RWO Multi-Attach fix). RWO allows multiple pods on one node,
/// so this co-locates the mover with the app pod already holding the volume.
///
/// **Kubernetes semantics are load-bearing here:** within
/// `requiredDuringSchedulingIgnoredDuringExecution`, multiple `nodeSelectorTerms` are
/// **OR'd** while `matchExpressions` within one term are **AND'd**. To *constrain*
/// (AND) the hostname requirement onto any user-supplied required nodeAffinity we
/// append the `hostname In [node]` expression to **every** existing term (creating a
/// single term when none exist). Appending a new *term* would OR it — letting the
/// scheduler satisfy the user's term *instead of* the hostname pin and defeating
/// co-location. `podAffinity`, the `preferred*` lists, and the flat `nodeSelector`
/// are preserved untouched. A hard (not preferred) pin is required: a soft pin lets
/// the scheduler pick another node, guaranteeing the Multi-Attach error.
pub fn pin_affinity_to_node(existing: Option<Affinity>, node: &str) -> Affinity {
    let requirement = NodeSelectorRequirement {
        key: HOSTNAME_LABEL.to_string(),
        operator: "In".to_string(),
        values: Some(vec![node.to_string()]),
    };
    let mut affinity = existing.unwrap_or_default();
    let node_affinity = affinity
        .node_affinity
        .get_or_insert_with(NodeAffinity::default);
    match node_affinity
        .required_during_scheduling_ignored_during_execution
        .as_mut()
    {
        // AND the hostname requirement into each existing term (OR'd terms stay OR'd,
        // but every alternative now also demands our node).
        Some(selector) if !selector.node_selector_terms.is_empty() => {
            for term in &mut selector.node_selector_terms {
                term.match_expressions
                    .get_or_insert_with(Vec::new)
                    .push(requirement.clone());
            }
        }
        // No required selector (or an empty term list): create one term carrying it.
        _ => {
            node_affinity.required_during_scheduling_ignored_during_execution =
                Some(NodeSelector {
                    node_selector_terms: vec![NodeSelectorTerm {
                        match_expressions: Some(vec![requirement]),
                        ..Default::default()
                    }],
                });
        }
    }
    affinity
}

/// Build an [`OwnerReference`] to a CR so child Job/ConfigMap are garbage
/// collected with it (controller owner reference, blocking-owner-deletion off).
pub fn owner_ref(kind: &str, name: &str, uid: &str) -> OwnerReference {
    OwnerReference {
        api_version: API_VERSION.to_string(),
        kind: kind.to_string(),
        name: name.to_string(),
        uid: uid.to_string(),
        controller: Some(true),
        block_owner_deletion: Some(false),
    }
}

#[cfg(test)]
mod tests;
