//! MinIO provisioning (plain + TLS, buckets) and the S3 credential sets the
//! Secrets are seeded from.

use anyhow::{Context, Result};
use k8s_openapi::api::core::v1::{ConfigMap, Pod, Secret};
use kube::Api;
use kube::api::{DeleteParams, PostParams};

use super::World;
use crate::apply::{Fixture, apply_all};
use crate::{builders, consts, default_timeout, poll_interval, wait};

impl World {
    pub(super) async fn ensure_minio(&self) -> Result<()> {
        let fixtures: Vec<Fixture> = vec![
            builders::minio_deployment(consts::OPERATOR_NS).into(),
            builders::minio_service(consts::OPERATOR_NS).into(),
            builders::opaque_secret(consts::OPERATOR_NS, consts::SECRET_S3_CREDS, &s3_creds())
                .into(),
            builders::opaque_secret(consts::OPERATOR_NS, consts::SECRET_S3_BADPW, &s3_badpw())
                .into(),
            // The #416 split layout: password and backend keys in SEPARATE Secrets,
            // so a pod injecting only one of them cannot connect.
            builders::opaque_secret(
                consts::OPERATOR_NS,
                consts::SECRET_S3_KEYS_ONLY,
                &s3_keys_only(),
            )
            .into(),
            builders::opaque_secret(
                consts::OPERATOR_NS,
                consts::SECRET_KOPIA_PW_ONLY,
                &kopia_pw_only(),
            )
            .into(),
            // Bucket-scoped credentials for the S3→S3 replication isolation scenario.
            builders::opaque_secret(
                consts::OPERATOR_NS,
                consts::SECRET_S3_REPL_SRC,
                &s3_repl_src_creds(),
            )
            .into(),
            builders::opaque_secret(
                consts::OPERATOR_NS,
                consts::SECRET_S3_REPL_DST,
                &s3_repl_dst_creds(),
            )
            .into(),
        ];
        apply_all(&self.client, &fixtures).await?;
        wait::deployment_ready(&self.client, consts::OPERATOR_NS, "minio").await?;
        self.ensure_buckets().await
    }

    /// Run the one-shot `mc` Pod to create the buckets, then clean it up. Deletes
    /// any leftover from a reused cluster first so the create can't 409.
    pub(super) async fn ensure_buckets(&self) -> Result<()> {
        const POD: &str = "mc-mkbucket";
        let api: Api<Pod> = Api::namespaced(self.client.clone(), consts::OPERATOR_NS);

        let _ = api.delete(POD, &DeleteParams::default()).await;
        crate::wait_until(
            "leftover mc-mkbucket cleared",
            default_timeout(),
            poll_interval(),
            || async {
                match api.get_opt(POD).await? {
                    Some(_) => Ok(None),
                    None => Ok(Some(())),
                }
            },
        )
        .await?;

        let pod = builders::mc_bucket_pod(consts::OPERATOR_NS, POD);
        api.create(&PostParams::default(), &pod)
            .await
            .context("create mc-mkbucket pod")?;
        wait::pod_succeeded(&self.client, consts::OPERATOR_NS, POD).await?;
        // Best-effort cleanup; the buckets persist on MinIO.
        let _ = api.delete(POD, &DeleteParams::default()).await;
        Ok(())
    }

    /// Stand up the **TLS** MinIO (`minio-tls`) behind a runtime-minted private
    /// CA, seed its serving Secret + the `minio-ca` ConfigMap, and create its
    /// bucket over HTTPS. This is the fixture for the `tls.caBundleRef`
    /// regression e2e (PR #364): a mover can only complete the bootstrap TLS
    /// handshake if the controller inlines the ConfigMap's CA PEM into the work
    /// spec (kopia `--root-ca-pem-base64`).
    ///
    /// Idempotency across test binaries: the running server reads its certs
    /// once at pod start, so if BOTH the serving Secret and the CA ConfigMap
    /// already exist (a reused cluster / an earlier binary), the existing
    /// material is kept — re-minting would desync the published CA from the
    /// cert the live server is presenting.
    pub(super) async fn ensure_minio_tls(&self) -> Result<()> {
        // Implies Minio: the scenario's Repository reads the shared
        // `kopia-s3-creds` Secret that `ensure_minio` seeds (the TLS instance
        // runs the same root user/password).
        self.minio.get_or_try_init(|| self.ensure_minio()).await?;

        let secrets: Api<Secret> = Api::namespaced(self.client.clone(), consts::OPERATOR_NS);
        let cms: Api<ConfigMap> = Api::namespaced(self.client.clone(), consts::OPERATOR_NS);
        let have_material = secrets
            .get_opt(consts::SECRET_MINIO_TLS_CERTS)
            .await
            .context("query existing minio-tls serving Secret")?
            .is_some()
            && cms
                .get_opt(consts::CM_MINIO_CA)
                .await
                .context("query existing minio-ca ConfigMap")?
                .is_some();
        if !have_material {
            let certs =
                builders::mint_minio_tls_certs().context("mint the MinIO private CA + leaf")?;
            let fixtures: Vec<Fixture> = vec![
                builders::opaque_secret(
                    consts::OPERATOR_NS,
                    consts::SECRET_MINIO_TLS_CERTS,
                    &[
                        (consts::KEY_MINIO_TLS_PUBLIC, &certs.cert_pem),
                        (consts::KEY_MINIO_TLS_PRIVATE, &certs.key_pem),
                    ],
                )
                .into(),
                builders::config_map(
                    consts::OPERATOR_NS,
                    consts::CM_MINIO_CA,
                    &[(consts::KEY_MINIO_CA, &certs.ca_pem)],
                )
                .into(),
            ];
            apply_all(&self.client, &fixtures).await?;
        }

        let fixtures: Vec<Fixture> = vec![
            builders::minio_tls_deployment(consts::OPERATOR_NS).into(),
            builders::minio_tls_service(consts::OPERATOR_NS).into(),
        ];
        apply_all(&self.client, &fixtures).await?;
        wait::deployment_ready(&self.client, consts::OPERATOR_NS, "minio-tls").await?;

        // Its bucket lives on THIS instance's storage, so the shared
        // `ensure_buckets` pod (plain HTTP against `minio`) cannot create it.
        const POD: &str = "mc-mkbucket-tls";
        let pods: Api<Pod> = Api::namespaced(self.client.clone(), consts::OPERATOR_NS);
        let _ = pods.delete(POD, &DeleteParams::default()).await;
        crate::wait_until(
            "leftover mc-mkbucket-tls cleared",
            default_timeout(),
            poll_interval(),
            || async {
                match pods.get_opt(POD).await? {
                    Some(_) => Ok(None),
                    None => Ok(Some(())),
                }
            },
        )
        .await?;
        pods.create(
            &PostParams::default(),
            &builders::mc_tls_bucket_pod(consts::OPERATOR_NS, POD),
        )
        .await
        .context("create mc-mkbucket-tls pod")?;
        wait::pod_succeeded(&self.client, consts::OPERATOR_NS, POD).await?;
        // Best-effort cleanup; the bucket persists on the TLS MinIO.
        let _ = pods.delete(POD, &DeleteParams::default()).await;
        Ok(())
    }
}

/// Repo password + valid S3 keys (the single-secret homelab layout).
pub(super) fn s3_creds() -> [(&'static str, &'static str); 3] {
    [
        (consts::KEY_KOPIA_PASSWORD, consts::KOPIA_PASSWORD),
        (consts::KEY_AWS_ACCESS_KEY_ID, consts::MINIO_USER),
        (consts::KEY_AWS_SECRET_ACCESS_KEY, consts::MINIO_PASS),
    ]
}

/// AWS keys ONLY — the backend half of the #416 split-secret layout.
fn s3_keys_only() -> [(&'static str, &'static str); 2] {
    [
        (consts::KEY_AWS_ACCESS_KEY_ID, consts::MINIO_USER),
        (consts::KEY_AWS_SECRET_ACCESS_KEY, consts::MINIO_PASS),
    ]
}

/// Repo password ONLY — the encryption half of the #416 split-secret layout.
fn kopia_pw_only() -> [(&'static str, &'static str); 1] {
    [(consts::KEY_KOPIA_PASSWORD, consts::KOPIA_PASSWORD)]
}

/// Valid S3 keys but a WRONG repo password (safe-create guard scenario).
fn s3_badpw() -> [(&'static str, &'static str); 3] {
    [
        (consts::KEY_KOPIA_PASSWORD, consts::KOPIA_BADPW),
        (consts::KEY_AWS_ACCESS_KEY_ID, consts::MINIO_USER),
        (consts::KEY_AWS_SECRET_ACCESS_KEY, consts::MINIO_PASS),
    ]
}

/// Repo password + the SOURCE-scoped S3 keys (can write only the source bucket).
fn s3_repl_src_creds() -> [(&'static str, &'static str); 3] {
    [
        (consts::KEY_KOPIA_PASSWORD, consts::KOPIA_PASSWORD),
        (consts::KEY_AWS_ACCESS_KEY_ID, consts::S3_REPL_SRC_KEY),
        (
            consts::KEY_AWS_SECRET_ACCESS_KEY,
            consts::S3_REPL_SRC_SECRET,
        ),
    ]
}

/// Repo password + the DESTINATION-scoped S3 keys (can write only the dest bucket).
fn s3_repl_dst_creds() -> [(&'static str, &'static str); 3] {
    [
        (consts::KEY_KOPIA_PASSWORD, consts::KOPIA_PASSWORD),
        (consts::KEY_AWS_ACCESS_KEY_ID, consts::S3_REPL_DST_KEY),
        (
            consts::KEY_AWS_SECRET_ACCESS_KEY,
            consts::S3_REPL_DST_SECRET,
        ),
    ]
}
