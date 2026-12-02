//! [`MoverJobInputs`]: everything [`build_job`] needs to
//! assemble a mover run's `Job` (and a bootstrap run's result `ConfigMap`).

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::{
    Affinity, LocalObjectReference, PodSecurityContext, ResourceRequirements, SecurityContext,
    Toleration,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;

use super::{CacheVolume, CredsEnvFrom, JobLimits, VolumeMountSpec};
use crate::workspec::MoverWorkSpec;

// Doc-link targets only (rustdoc resolves intra-doc links in this scope).
#[cfg(doc)]
use super::{DEEP_SCRATCH_PATH, build_job, parse_image_pull_secrets};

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
