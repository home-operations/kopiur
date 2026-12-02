//! **Pure** object builders: the work-spec `ConfigMap`, the generated-auth
//! `Secret`, the server `Deployment`, and its `Service`.

use std::collections::BTreeMap;

use k8s_openapi::api::apps::v1::{Deployment, DeploymentSpec, DeploymentStrategy};
use k8s_openapi::api::core::v1::{
    ConfigMap, ConfigMapVolumeSource, Container, EmptyDirVolumeSource, EnvFromSource, EnvVar,
    NFSVolumeSource, PersistentVolumeClaimVolumeSource, PodSpec, PodTemplateSpec, Probe, Secret,
    SecretEnvSource, Service, ServicePort, ServiceSpec, TCPSocketAction, Volume, VolumeMount,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;

use kopiur_api::common::{
    hardened_pod_security_context, hardened_security_context, merge_pod_security_context,
};

use super::inputs::{ResolvedAuth, build_server_work_spec};
use super::inputs::{ServerBuildInputs, ServerRepoVolume, server_spec_hash};
use super::layout::{
    SERVER_CACHE_DIR, SERVER_CONFIG_FILE, SERVER_LOG_DIR, SERVER_SPEC_MOUNT, object_labels,
    server_object_name,
};
use super::layout::{
    SERVER_CONFIG_DIR, SERVER_SPEC_ENV, SERVER_SPEC_FILE, generated_secret_name, selector_labels,
};

/// Build the `ConfigMap` carrying the serialized server work spec.
pub fn build_server_config_map(
    inputs: &ServerBuildInputs<'_>,
) -> Result<ConfigMap, serde_json::Error> {
    let json = serde_json::to_string_pretty(&build_server_work_spec(inputs))?;
    Ok(ConfigMap {
        metadata: inputs.meta(&server_object_name(inputs.instance)),
        data: Some(BTreeMap::from([(SERVER_SPEC_FILE.to_string(), json)])),
        ..Default::default()
    })
}

/// Build the operator-owned `Secret` for `Generate` auth. The data is set ONCE on
/// create; the reconciler never re-applies it (which would rotate the password).
pub fn build_generated_secret(
    inputs: &ServerBuildInputs<'_>,
    username: &str,
    password: &str,
) -> Secret {
    Secret {
        metadata: inputs.meta(&generated_secret_name(inputs.instance)),
        string_data: Some(BTreeMap::from([
            ("username".to_string(), username.to_string()),
            ("password".to_string(), password.to_string()),
        ])),
        type_: Some("Opaque".to_string()),
        ..Default::default()
    }
}

/// Build the server `Deployment`: `replicas: 1`, `strategy: Recreate`, the mover
/// image run as `serve`, hardened securityContext, emptyDir config+cache, and a TCP
/// readiness/liveness probe on the server port.
pub fn build_server_deployment(inputs: &ServerBuildInputs<'_>) -> Deployment {
    let name = server_object_name(inputs.instance);
    let sec_ctx = inputs
        .security_context
        .clone()
        .unwrap_or_else(hardened_security_context);
    // Pod-level securityContext: the hardened base (fsGroup) overlaid by any
    // override, exactly as movers resolve it (ADR-0004 §2). This is what lets the
    // server carry `supplementalGroups` to write a group-owned NFS/RWX backend —
    // `fsGroup` alone is silently ignored by the kubelet for in-tree NFS mounts.
    // No `merge_context_pair` needed here: the container context is replace-not-merge
    // and the only lower layer (hardened) pins no identity, so cross-dimension
    // shadowing cannot arise.
    let pod_sec_ctx = match &inputs.pod_security_context {
        Some(over) => merge_pod_security_context(&hardened_pod_security_context(), over),
        None => hardened_pod_security_context(),
    };

    // Volumes: work-spec ConfigMap (ro), writable config + cache (emptyDir), and the
    // repo PVC (rw) for filesystem backends.
    let mut volumes = vec![
        Volume {
            name: "server-spec".to_string(),
            config_map: Some(ConfigMapVolumeSource {
                name: name.clone(),
                ..Default::default()
            }),
            ..Default::default()
        },
        Volume {
            name: "config".to_string(),
            empty_dir: Some(EmptyDirVolumeSource::default()),
            ..Default::default()
        },
        Volume {
            name: "cache".to_string(),
            empty_dir: Some(EmptyDirVolumeSource::default()),
            ..Default::default()
        },
    ];
    let mut volume_mounts = vec![
        VolumeMount {
            name: "server-spec".to_string(),
            mount_path: SERVER_SPEC_MOUNT.to_string(),
            read_only: Some(true),
            ..Default::default()
        },
        VolumeMount {
            name: "config".to_string(),
            mount_path: SERVER_CONFIG_DIR.to_string(),
            ..Default::default()
        },
        VolumeMount {
            name: "cache".to_string(),
            mount_path: SERVER_CACHE_DIR.to_string(),
            ..Default::default()
        },
    ];
    // The repo volume for a filesystem-backend server. Exhaustive over
    // [`ServerRepoVolume`] (ADR §5.5): a PVC (must be RWX, checked at reconcile) or
    // an inline NFS export (multi-writer by nature). Object stores have no volume.
    match &inputs.repo_volume {
        Some(ServerRepoVolume::Pvc(pvc)) => {
            volumes.push(Volume {
                name: "repo".to_string(),
                persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                    claim_name: pvc.claim_name.clone(),
                    read_only: Some(pvc.read_only),
                }),
                ..Default::default()
            });
            volume_mounts.push(VolumeMount {
                name: "repo".to_string(),
                mount_path: pvc.mount_path.clone(),
                ..Default::default()
            });
        }
        Some(ServerRepoVolume::Nfs {
            server,
            path,
            mount_path,
        }) => {
            volumes.push(Volume {
                name: "repo".to_string(),
                nfs: Some(NFSVolumeSource {
                    server: server.clone(),
                    path: path.clone(),
                    read_only: Some(false),
                }),
                ..Default::default()
            });
            volume_mounts.push(VolumeMount {
                name: "repo".to_string(),
                mount_path: mount_path.clone(),
                ..Default::default()
            });
        }
        None => {}
    }

    // Non-secret env. Credentials arrive via envFrom (repo creds) + a secretKeyRef
    // (UI password); usernames/ports are non-secret.
    let mut env = vec![
        EnvVar {
            name: SERVER_SPEC_ENV.to_string(),
            value: Some(format!("{SERVER_SPEC_MOUNT}/{SERVER_SPEC_FILE}")),
            value_from: None,
        },
        EnvVar {
            name: kopiur_kopia::env::CONFIG_PATH_ENV.to_string(),
            value: Some(SERVER_CONFIG_FILE.to_string()),
            value_from: None,
        },
        EnvVar {
            name: kopiur_kopia::env::CACHE_DIRECTORY_ENV.to_string(),
            value: Some(SERVER_CACHE_DIR.to_string()),
            value_from: None,
        },
        EnvVar {
            name: kopiur_kopia::env::LOG_DIR_ENV.to_string(),
            value: Some(SERVER_LOG_DIR.to_string()),
            value_from: None,
        },
        EnvVar {
            name: kopiur_kopia::env::CHECK_FOR_UPDATES_ENV.to_string(),
            value: Some("false".to_string()),
            value_from: None,
        },
    ];
    if let ResolvedAuth::Password {
        password_secret,
        password_key,
        ..
    } = &inputs.auth
    {
        env.push(kopiur_mover::jobs::secret_key_env(
            kopiur_mover::env::SERVER_PASSWORD,
            password_secret,
            password_key,
        ));
    }

    // A repository password stored under a custom Secret key: `envFrom` cannot
    // rename it, so map it onto `KOPIA_PASSWORD` explicitly (#725).
    env.extend(crate::jobs::creds_password_env(&inputs.creds_secrets));

    // Repo creds (KOPIA_PASSWORD + backend creds) via envFrom — one entry per
    // distinct Secret, exactly like the mover Job, so an object-store repo whose
    // password and backend keys live in separate Secrets both reach kopia (#416).
    let env_from: Vec<EnvFromSource> = inputs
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
        .collect();

    let probe = Probe {
        tcp_socket: Some(TCPSocketAction {
            port: IntOrString::Int(inputs.port as i32),
            host: None,
        }),
        initial_delay_seconds: Some(5),
        period_seconds: Some(10),
        ..Default::default()
    };

    let container = Container {
        name: "kopia-server".to_string(),
        image: Some(inputs.image.to_string()),
        image_pull_policy: inputs.image_pull_policy.map(str::to_string),
        // The mover image's entrypoint is the mover binary; `serve` selects the
        // long-lived server path (connect-then-exec kopia server start).
        args: Some(vec!["serve".to_string()]),
        env: Some(env),
        env_from: Some(env_from),
        ports: Some(vec![k8s_openapi::api::core::v1::ContainerPort {
            name: Some("http".to_string()),
            container_port: inputs.port as i32,
            protocol: Some("TCP".to_string()),
            ..Default::default()
        }]),
        volume_mounts: Some(volume_mounts),
        resources: inputs.resources.clone(),
        security_context: Some(sec_ctx),
        readiness_probe: Some(probe.clone()),
        liveness_probe: Some(probe),
        ..Default::default()
    };

    let pod_spec = PodSpec {
        containers: vec![container],
        volumes: Some(volumes),
        service_account_name: inputs.service_account.map(str::to_string),
        image_pull_secrets: crate::jobs::image_pull_secrets_field(inputs.image_pull_secrets),
        security_context: Some(pod_sec_ctx),
        ..Default::default()
    };

    // Pod-template labels: the shared object labels, plus the Azure
    // workload-identity opt-in when the backend federates via Azure (label-gated
    // webhook; never on the immutable selector, and absent otherwise so non-Azure
    // Deployments stay byte-identical across upgrades).
    let mut pod_labels = object_labels(inputs.instance, &inputs.extra_labels);
    if inputs.azure_workload_identity {
        pod_labels.insert(
            kopiur_api::consts::AZURE_WORKLOAD_IDENTITY_LABEL.to_string(),
            kopiur_api::consts::AZURE_WORKLOAD_IDENTITY_LABEL_VALUE.to_string(),
        );
    }

    Deployment {
        metadata: inputs.meta(&name),
        spec: Some(DeploymentSpec {
            replicas: Some(1),
            // Recreate: a RollingUpdate would double-bind the server port (and
            // double-mount the repo PVC) during a rollout.
            strategy: Some(DeploymentStrategy {
                type_: Some("Recreate".to_string()),
                rolling_update: None,
            }),
            selector: LabelSelector {
                match_labels: Some(selector_labels(inputs.instance)),
                match_expressions: None,
            },
            template: PodTemplateSpec {
                metadata: Some(ObjectMeta {
                    labels: Some(pod_labels),
                    // The server reads its work spec from the mounted ConfigMap,
                    // and a ConfigMap content change never restarts a running
                    // pod — so the template pins a hash of the spec: any change
                    // (a rotated CA bundle, port, auth mode) moves the
                    // annotation and rolls the Deployment (Recreate strategy).
                    annotations: Some(BTreeMap::from([(
                        crate::consts::SERVER_SPEC_HASH_ANNOTATION.to_string(),
                        server_spec_hash(inputs),
                    )])),
                    ..Default::default()
                }),
                spec: Some(pod_spec),
            },
            ..Default::default()
        }),
        status: None,
    }
}

/// Build the `Service` exposing the server. ClusterIP by default; only a `Service`
/// is ever created — Ingress/HTTPRoute is the user's responsibility.
pub fn build_server_service(inputs: &ServerBuildInputs<'_>) -> Service {
    let mut meta = inputs.meta(&server_object_name(inputs.instance));
    if !inputs.service_annotations.is_empty() {
        meta.annotations = Some(inputs.service_annotations.clone());
    }
    Service {
        metadata: meta,
        spec: Some(ServiceSpec {
            type_: Some(inputs.service_type.to_string()),
            selector: Some(selector_labels(inputs.instance)),
            ports: Some(vec![ServicePort {
                name: Some("http".to_string()),
                port: inputs.port as i32,
                target_port: Some(IntOrString::Int(inputs.port as i32)),
                protocol: Some("TCP".to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        }),
        status: None,
    }
}
