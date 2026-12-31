//! Applying the desired server objects in one namespace (`ensure_in`), and
//! resolving the CR's UI auth into the builder's [`ResolvedAuth`].

use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;

use super::build::build_server_deployment;
use super::build::{build_generated_secret, build_server_config_map, build_server_service};
use super::inputs::PvcMount;
use super::inputs::{ResolvedAuth, ServerBuildInputs, ServerRepoVolume};
use super::layout::server_object_name;
use super::layout::{generated_secret_name, selector_labels};
use super::plan::ServerCredsSource;
use super::plan::plan_server_creds;
use super::reconcile::map_server_secret_error;
use super::reconcile::{ServerReconcileCtx, ServerStatusPin};

pub(super) async fn ensure_in(
    rc: &ServerReconcileCtx<'_>,
    namespace: &str,
) -> crate::error::Result<ServerStatusPin> {
    use crate::error::Error;
    use crate::io;
    use kopiur_api::backend::{Backend, BackendRef, RepoVolume};

    let server = rc
        .server
        .ok_or_else(|| Error::Invariant("ensure_in called with no server spec".into()))?;
    let port = server
        .service
        .as_ref()
        .map(|s| s.resolved_port())
        .unwrap_or(kopiur_api::server::DEFAULT_SERVER_PORT);
    let service_type = server
        .service
        .as_ref()
        .map(|s| s.r#type.as_str())
        .unwrap_or("ClusterIP");
    let service_annotations = server
        .service
        .as_ref()
        .map(|s| s.annotations.clone())
        .unwrap_or_default();

    // Filesystem backend → mount the repo volume. A PVC MUST be ReadWriteMany so a
    // long-lived server can co-mount it with backup/restore movers; an inline NFS
    // export is multi-writer by nature. A bare path (no volume) is node-local and
    // unreachable by the server pod, so it is rejected. Object stores connect over
    // the network and need no volume. Exhaustive over `RepoVolume` (ADR §5.5).
    let repo_volume = match rc.backend {
        Backend::Filesystem(fs) => match &fs.volume {
            Some(RepoVolume::Pvc(pvc)) => {
                let modes = io::pvc_access_modes(rc.client, namespace, &pvc.name).await?;
                if !modes.iter().any(|m| m == "ReadWriteMany") {
                    return Err(Error::Validation(format!(
                        "spec.server on a filesystem Repository requires PVC {namespace}/{} \
                         to be ReadWriteMany so movers can still mount it; got accessModes \
                         {modes:?}",
                        pvc.name
                    )));
                }
                Some(ServerRepoVolume::Pvc(PvcMount {
                    claim_name: pvc.name.clone(),
                    mount_path: fs.path.clone(),
                    read_only: false,
                }))
            }
            Some(RepoVolume::Nfs(nfs)) => Some(ServerRepoVolume::Nfs {
                server: nfs.server.clone(),
                path: nfs.path.clone(),
                mount_path: fs.path.clone(),
            }),
            None => {
                return Err(Error::Validation(
                    "spec.server on a filesystem Repository requires backend.filesystem.volume \
                     (a pvc or nfs export); a node-local path is not reachable by the server pod"
                        .into(),
                ));
            }
        },
        Backend::S3(_)
        | Backend::Azure(_)
        | Backend::Gcs(_)
        | Backend::B2(_)
        | Backend::Sftp(_)
        | Backend::WebDav(_)
        | Backend::Rclone(_)
        | Backend::Gdrive(_) => None,
        // Nothing to mount, and it is refused below.
        Backend::KopiaServer(_) => None,
    };

    // Credential Secrets the Deployment env-injects (KOPIA_PASSWORD + backend
    // creds): EVERY distinct Secret the repository references, resolved by the
    // same helper every mover uses — injecting only the encryption Secret used to
    // drop a split layout's backend keys entirely (#416). Cross-namespace sources
    // (ClusterRepository) are mirrored into the server namespace, which envFrom
    // can't otherwise reach; mirror slots not used this round are reaped.
    let refs = io::mover_creds_secret_refs(rc.backend, rc.encryption, rc.repo_namespace.as_deref());
    let creds_plan = plan_server_creds(
        rc.instance,
        namespace,
        &refs,
        rc.is_cluster,
        rc.operator_namespace.as_deref(),
    );
    for source in &creds_plan.sources {
        match source {
            ServerCredsSource::Direct { .. } => {}
            ServerCredsSource::Mirrored {
                src_namespace,
                src_name,
                mirror_name,
            } => {
                let mut labels = selector_labels(rc.instance);
                labels.extend(rc.extra_labels.clone());
                let dst = k8s_openapi::api::core::v1::Secret {
                    metadata: ObjectMeta {
                        name: Some(mirror_name.clone()),
                        namespace: Some(namespace.to_string()),
                        labels: Some(labels),
                        owner_references: rc.owner.clone().map(|o| vec![o]),
                        ..Default::default()
                    },
                    ..Default::default()
                };
                io::mirror_secret(rc.client, src_namespace, src_name, dst)
                    .await
                    .map_err(|e| map_server_secret_error(e, mirror_name, namespace))?;
            }
        }
    }
    for stale in &creds_plan.reap {
        // Best-effort: a failed reap must not wedge the server ensure — the
        // mirror is operator-owned and the next reconcile retries.
        if let Err(e) = io::delete_secret_if_present(rc.client, namespace, stale).await {
            tracing::warn!(
                secret = %stale,
                namespace,
                error = %e,
                "could not delete a stale kopia web-UI credential copy; retrying next reconcile"
            );
        }
    }
    let creds_secrets = io::storage_creds(
        creds_plan
            .sources
            .iter()
            .map(|s| s.env_from_name().to_string())
            .collect(),
        rc.encryption,
    );

    // The identity the server pod runs as: the backend's workload-identity SA
    // (preflighted), or the minted mover SA, or the namespace default.
    let identity =
        io::ensure_server_identity(rc.client, namespace, rc.backend, rc.service_account).await?;

    // Resolve auth → builder form + (for Generate) the credentials to mint once.
    let (auth, generated_secret_ref) = resolve_auth(rc, namespace, server).await?;

    // Effective read-only = the repository's ReadOnly mode OR an explicit
    // `spec.server.readOnly`. Either makes the served connection read-only so the UI
    // cannot mutate the repository. Pinned to status below.
    let read_only = rc.read_only_mode || server.read_only.unwrap_or(false);

    // The served kopia connection needs the same private-CA trust a mover gets:
    // resolve the backend's `tls.caBundleRef` with the served repo kind's
    // namespace semantics (Repository → its own namespace, ClusterRepository →
    // the operator's). kopia persists the CA in the connection config at
    // connect time, so inlining it into the server work spec covers the exec'd
    // `kopia server` too.
    let ca_bundle_pem = crate::io::resolve_backend_ca(
        rc.client,
        rc.backend,
        rc.repo_namespace.as_deref(),
        rc.operator_namespace.as_deref(),
    )
    .await?;
    let repository = match rc.backend.split() {
        BackendRef::Direct(storage) => {
            kopiur_mover::repo_meta::direct_to_repository_connect(&storage, ca_bundle_pem)
        }
        // Admission and the reconciler refuse `spec.server` beside a kopia server.
        BackendRef::Server(_) => {
            return Err(Error::Invariant(
                "a web UI was requested for a repository behind a kopia server".into(),
            ));
        }
    };
    let inputs = ServerBuildInputs {
        instance: rc.instance,
        namespace,
        owner: rc.owner.clone(),
        extra_labels: rc.extra_labels.clone(),
        image: rc.image,
        image_pull_policy: rc.image_pull_policy,
        image_pull_secrets: rc.image_pull_secrets,
        service_account: identity.service_account.as_deref(),
        repository,
        read_only,
        port,
        service_type,
        service_annotations,
        auth: auth.clone(),
        creds_secrets,
        azure_workload_identity: identity.azure_workload_identity,
        repo_volume,
        resources: server.resources.clone(),
        security_context: server.security_context.clone(),
        pod_security_context: server.pod_security_context.clone(),
    };

    // Generate auth: create the Secret ONCE (never re-apply → never rotate).
    if let ResolvedAuth::Password {
        password_secret, ..
    } = &auth
        && generated_secret_ref.is_some()
    {
        let pw = io::random_password();
        let username = match server.auth.as_ref() {
            Some(kopiur_api::server::ServerAuth::Generate(g)) => {
                g.username.clone().unwrap_or_else(|| "kopia".to_string())
            }
            _ => "kopia".to_string(),
        };
        let secret = build_generated_secret(&inputs, &username, &pw);
        debug_assert_eq!(
            secret.metadata.name.as_deref(),
            Some(password_secret.as_str())
        );
        io::ensure_secret_once(rc.client, namespace, &secret)
            .await
            .map_err(|e| map_server_secret_error(e, password_secret, namespace))?;
    }

    let cm = build_server_config_map(&inputs)?;
    let dep = build_server_deployment(&inputs);
    let svc = build_server_service(&inputs);
    io::apply_server_objects(
        rc.client,
        namespace,
        &server_object_name(rc.instance),
        &cm,
        &dep,
        &svc,
    )
    .await?;

    Ok(ServerStatusPin {
        endpoint: format!(
            "{}.{}.svc:{}",
            server_object_name(rc.instance),
            namespace,
            port
        ),
        namespace: namespace.to_string(),
        auth_mode: server
            .auth
            .as_ref()
            .map(|a| a.kind_str().to_string())
            .unwrap_or_else(|| "Generate".to_string()),
        read_only,
        generated_secret_ref,
    })
}

/// Resolve the CR's `auth` into the builder's [`ResolvedAuth`] plus, for `Generate`,
/// the generated Secret name to pin in status. Reads the user Secret's username for
/// `SecretRef` (it goes to argv; non-secret).
async fn resolve_auth(
    rc: &ServerReconcileCtx<'_>,
    namespace: &str,
    server: &kopiur_api::server::ServerSpec,
) -> crate::error::Result<(ResolvedAuth, Option<String>)> {
    use crate::io;
    use kopiur_api::server::ServerAuth;

    match server.auth.as_ref() {
        // Omitted ⇒ Generate (the safe default).
        None | Some(ServerAuth::Generate(_)) => {
            let secret = generated_secret_name(rc.instance);
            let username = match server.auth.as_ref() {
                Some(ServerAuth::Generate(g)) => {
                    g.username.clone().unwrap_or_else(|| "kopia".to_string())
                }
                _ => "kopia".to_string(),
            };
            Ok((
                ResolvedAuth::Password {
                    username,
                    password_secret: secret.clone(),
                    password_key: "password".to_string(),
                },
                Some(secret),
            ))
        }
        Some(ServerAuth::SecretRef(s)) => {
            let username =
                io::read_secret_value(rc.client, namespace, &s.name, &s.username_key).await?;
            Ok((
                ResolvedAuth::Password {
                    username,
                    password_secret: s.name.clone(),
                    password_key: s.password_key.clone(),
                },
                None,
            ))
        }
        Some(ServerAuth::Insecure(_)) => Ok((ResolvedAuth::None, None)),
    }
}
