//! Provisioning for the non-MinIO backends: SFTP, WebDAV, the HTTP echo hook
//! receiver, rclone, and NFS.

use anyhow::{Context, Result};
use k8s_openapi::api::core::v1::Service;
use kube::Api;

use super::World;
use crate::apply::{Fixture, apply_all};
use crate::{builders, consts, wait};

impl World {
    /// Stand up the in-cluster SFTP server (fixed host key + the client's
    /// authorized public key) and seed the SFTP credentials Secret the mover
    /// reads (private key + known_hosts + repo password). Needs a backup source,
    /// so it depends on the filesystem fixtures.
    pub(super) async fn ensure_sftp(&self) -> Result<()> {
        self.fs.get_or_try_init(|| self.ensure_filesystem()).await?;
        let fixtures: Vec<Fixture> = vec![
            // Server-side material mounted into the sftp Deployment.
            builders::opaque_secret(
                consts::OPERATOR_NS,
                consts::SECRET_SFTP_SERVER,
                &[
                    (consts::KEY_SFTP_AUTHORIZED, consts::SFTP_CLIENT_PUBLIC_KEY),
                    (consts::KEY_SFTP_HOST_KEY, consts::SFTP_HOST_PRIVATE_KEY),
                    (
                        consts::KEY_SFTP_ONLY_ED25519,
                        consts::SFTP_ONLY_ED25519_SCRIPT,
                    ),
                ],
            )
            .into(),
            // Client-side credentials the mover materializes into files.
            builders::opaque_secret(
                consts::OPERATOR_NS,
                consts::SECRET_SFTP_CREDS,
                &[
                    (consts::KEY_KOPIA_PASSWORD, consts::KOPIA_PASSWORD),
                    (consts::KEY_SFTP_KEY_DATA, consts::SFTP_CLIENT_PRIVATE_KEY),
                    (consts::KEY_SFTP_KNOWN_HOSTS, consts::SFTP_KNOWN_HOSTS),
                ],
            )
            .into(),
            builders::sftp_deployment(consts::OPERATOR_NS).into(),
            builders::sftp_service(consts::OPERATOR_NS).into(),
        ];
        apply_all(&self.client, &fixtures).await?;
        wait::deployment_ready(&self.client, consts::OPERATOR_NS, "sftp").await
    }

    /// Stand up the in-cluster WebDAV server (basic auth) and seed the WebDAV
    /// credentials Secret the mover reads. Needs a backup source.
    pub(super) async fn ensure_webdav(&self) -> Result<()> {
        self.fs.get_or_try_init(|| self.ensure_filesystem()).await?;
        let fixtures: Vec<Fixture> = vec![
            builders::opaque_secret(
                consts::OPERATOR_NS,
                consts::SECRET_WEBDAV_CREDS,
                &[
                    (consts::KEY_KOPIA_PASSWORD, consts::KOPIA_PASSWORD),
                    (consts::KEY_WEBDAV_USERNAME, consts::WEBDAV_USER),
                    (consts::KEY_WEBDAV_PASSWORD, consts::WEBDAV_PASSWORD),
                ],
            )
            .into(),
            builders::webdav_deployment(consts::OPERATOR_NS).into(),
            builders::webdav_service(consts::OPERATOR_NS).into(),
        ];
        apply_all(&self.client, &fixtures).await?;
        wait::deployment_ready(&self.client, consts::OPERATOR_NS, "webdav").await
    }

    /// Stand up the in-cluster HTTP header-echo receiver (`mendhak/http-https-echo`)
    /// the `httpRequest`-hook headers e2e (#290) posts to. It logs every request's
    /// headers as JSON on stdout, so the scenario proves a hook header arrived by
    /// reading the pod logs. Needs a backup source (the Snapshot whose post-hook
    /// fires), so it depends on the filesystem fixtures. No credentials Secret —
    /// the echo authenticates nothing.
    pub(super) async fn ensure_http_echo(&self) -> Result<()> {
        self.fs.get_or_try_init(|| self.ensure_filesystem()).await?;
        let fixtures: Vec<Fixture> = vec![
            builders::http_echo_deployment(consts::OPERATOR_NS).into(),
            builders::http_echo_service(consts::OPERATOR_NS).into(),
        ];
        apply_all(&self.client, &fixtures).await?;
        wait::deployment_ready(&self.client, consts::OPERATOR_NS, "http-echo").await
    }

    /// Seed the rclone credentials Secret (an `rclone.conf` whose `s3` remote
    /// targets the in-cluster MinIO). Implies MinIO + its `kopiur-rclone` bucket.
    pub(super) async fn ensure_rclone(&self) -> Result<()> {
        self.minio.get_or_try_init(|| self.ensure_minio()).await?;
        let conf = rclone_config();
        let fixtures: Vec<Fixture> = vec![
            builders::opaque_secret(
                consts::OPERATOR_NS,
                consts::SECRET_RCLONE_CREDS,
                &[
                    (consts::KEY_KOPIA_PASSWORD, consts::KOPIA_PASSWORD),
                    (consts::KEY_RCLONE_CONFIG, &conf),
                ],
            )
            .into(),
        ];
        apply_all(&self.client, &fixtures).await
    }

    /// Stand up the in-cluster NFS server (exports `/exports`) and seed the NFS
    /// repo credentials Secret (just the repo password — NFS, like the filesystem
    /// backend, needs no backend `auth`). Implies a backup source/dest PVC.
    pub(super) async fn ensure_nfs(&self) -> Result<String> {
        self.fs.get_or_try_init(|| self.ensure_filesystem()).await?;
        let fixtures: Vec<Fixture> = vec![
            builders::opaque_secret(
                consts::OPERATOR_NS,
                consts::SECRET_NFS_CREDS,
                &[(consts::KEY_KOPIA_PASSWORD, consts::KOPIA_PASSWORD)],
            )
            .into(),
            builders::nfs_deployment(consts::OPERATOR_NS).into(),
            builders::nfs_service(consts::OPERATOR_NS).into(),
        ];
        apply_all(&self.client, &fixtures).await?;
        wait::deployment_ready(&self.client, consts::OPERATOR_NS, "nfs").await?;
        // Resolve the Service ClusterIP scenarios mount by — the FQDN is not
        // resolvable in the node netns where the kubelet mounts the NFS volume.
        let svcs: Api<Service> = Api::namespaced(self.client.clone(), consts::OPERATOR_NS);
        let svc = svcs
            .get("nfs")
            .await
            .context("read nfs Service to resolve its ClusterIP")?;
        let cluster_ip = svc
            .spec
            .and_then(|s| s.cluster_ip)
            .filter(|ip| !ip.is_empty() && ip != "None")
            .context("nfs Service has no usable ClusterIP")?;
        Ok(cluster_ip)
    }
}

/// An `rclone.conf` defining the `miniors3` remote (an rclone `s3` provider
/// pointing at the in-cluster MinIO over plain HTTP). The mover materializes
/// this from the credentials Secret and forwards it to rclone via `--config`.
fn rclone_config() -> String {
    format!(
        "[miniors3]\n\
         type = s3\n\
         provider = Minio\n\
         access_key_id = {user}\n\
         secret_access_key = {pass}\n\
         endpoint = http://{endpoint}\n\
         region = us-east-1\n\
         force_path_style = true\n",
        user = consts::MINIO_USER,
        pass = consts::MINIO_PASS,
        endpoint = consts::MINIO_ENDPOINT,
    )
}
