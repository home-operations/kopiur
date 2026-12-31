//! Mover `Job` + result `ConfigMap` assembly: the managed label sets, the pod
//! spec (volumes, env, probe, placement) and the `Job` wrapper, plus the
//! owner reference that ties both to their CR.

use std::collections::BTreeMap;

use k8s_openapi::api::batch::v1::{Job, JobSpec};
use k8s_openapi::api::core::v1::{
    ConfigMap, Container, EnvFromSource, PodSpec, PodTemplateSpec, SecretEnvSource, Volume,
    VolumeMount,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, OwnerReference};
use kopiur_api::consts::API_VERSION;

use super::volumes::cache_volume_source;
use super::{
    BuildJobError, CacheVolume, DEEP_SCRATCH_PATH, DEFAULT_JOB_ACTIVE_DEADLINE_SECONDS,
    MAX_WORK_SPEC_BYTES, MoverJobInputs, RESULT_CONFIGMAP_ENV, WORK_SPEC_ENV, creds_password_env,
    escape_env_value, image_pull_secrets_field,
};
use crate::workspec::{MoverWorkSpec, RepositoryConnect};

/// `SSL_CERT_FILE`, when the run's repository is a kopia server verified with a CA
/// bundle. The mover writes the bundle to that path before it runs kopia.
fn server_ca_env(work_spec: &MoverWorkSpec) -> Option<k8s_openapi::api::core::v1::EnvVar> {
    let file = match &work_spec.repository {
        RepositoryConnect::Direct(_) => None,
        RepositoryConnect::Server(server) => server.ca_file(),
    }?;
    Some(k8s_openapi::api::core::v1::EnvVar {
        name: crate::env::SSL_CERT_FILE.to_string(),
        value: Some(file.to_string()),
        value_from: None,
    })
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
    // A kopia server's CA bundle. Here rather than on the mover's own kopia client, so
    // that a command exec'd into a browse session's pod finds the bundle too.
    env.extend(server_ca_env(inputs.work_spec));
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
