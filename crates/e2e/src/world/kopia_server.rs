//! Provisioning for [`Need::KopiaServer`](super::Need::KopiaServer).

use anyhow::{Context, Result};

use super::World;
use super::tls::ServingMaterial;
use crate::apply::{Fixture, apply_all};
use crate::kopia_server::KopiaServer;
use crate::{builders, consts, wait};

impl World {
    /// Stand up the kopia server and return its handle. The certificate is minted once
    /// per cluster and kept, so the fingerprint a repository pinned stays right.
    pub(super) async fn ensure_kopia_server(&self) -> Result<KopiaServer> {
        // The backup source and restore destination the scenarios use.
        self.fs.get_or_try_init(|| self.ensure_filesystem()).await?;

        let material = ServingMaterial {
            secret: consts::SECRET_KOPIA_SERVER_TLS,
            cert_key: consts::KEY_KOPIA_SERVER_CERT,
            private_key: consts::KEY_KOPIA_SERVER_KEY,
            ca_config_map: consts::CM_KOPIA_SERVER_CA,
            ca_key: consts::KEY_KOPIA_SERVER_CA,
        };
        let cert = self
            .ensure_serving_material(&material, || {
                let names = builders::kopia_server_san_names();
                builders::mint_serving_certs("kopiur-e2e-kopia-server-ca", names)
            })
            .await?;
        let fingerprint = builders::cert_fingerprint(&cert).context("kopia server certificate")?;

        let ns = consts::OPERATOR_NS;
        let fixtures: Vec<Fixture> = vec![
            builders::dynamic_pvc(ns, consts::PVC_KOPIA_SERVER, "1Gi").into(),
            builders::kopia_server_deployment(ns).into(),
            builders::kopia_server_service(ns).into(),
        ];
        apply_all(&self.client, &fixtures).await?;
        wait::deployment_ready(&self.client, ns, consts::KOPIA_SERVER_NAME).await?;

        let server = KopiaServer::new(self.client.clone(), fingerprint);
        // The rollout can count as complete while a server that an earlier scenario
        // stopped is still starting.
        server.wait_ready().await?;
        server.reset_logins().await?;
        Ok(server)
    }
}
