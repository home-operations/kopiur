//! Certificates for the HTTPS fixtures, minted once per cluster.

use anyhow::{Context, Result};
use k8s_openapi::api::core::v1::{ConfigMap, Secret};
use kube::Api;

use super::World;
use crate::apply::{Fixture, apply_all};
use crate::builders::{self, ServingCerts};
use crate::consts;

/// Where one fixture's certificate lives in the operator namespace.
pub(super) struct ServingMaterial {
    /// Secret mounted into the server.
    pub secret: &'static str,
    /// The leaf certificate's key in `secret`.
    pub cert_key: &'static str,
    /// The private key's key in `secret`.
    pub private_key: &'static str,
    /// `ConfigMap` holding the CA for clients.
    pub ca_config_map: &'static str,
    /// The CA's key in `ca_config_map`.
    pub ca_key: &'static str,
}

impl World {
    /// Publish a certificate and its CA, and return the certificate's PEM.
    ///
    /// Existing material is kept when both objects are there (a reused cluster, an
    /// earlier test binary). A running server reads its certificate once at start, so
    /// minting again would publish a CA and fingerprint that do not match it.
    pub(super) async fn ensure_serving_material(
        &self,
        at: &ServingMaterial,
        mint: impl FnOnce() -> Result<ServingCerts, rcgen::Error>,
    ) -> Result<Vec<u8>> {
        let ns = consts::OPERATOR_NS;
        let secrets: Api<Secret> = Api::namespaced(self.client.clone(), ns);
        let config_maps: Api<ConfigMap> = Api::namespaced(self.client.clone(), ns);
        let secret = secrets
            .get_opt(at.secret)
            .await
            .with_context(|| format!("query serving Secret {}", at.secret))?;
        let ca = config_maps
            .get_opt(at.ca_config_map)
            .await
            .with_context(|| format!("query CA ConfigMap {}", at.ca_config_map))?;
        if let (Some(secret), Some(_)) = (secret, ca) {
            let cert = secret.data.and_then(|mut data| data.remove(at.cert_key));
            return cert
                .map(|bytes| bytes.0)
                .with_context(|| format!("Secret {} has no key {}", at.secret, at.cert_key));
        }

        let certs = mint().with_context(|| format!("mint the certificate for {}", at.secret))?;
        let leaf = [
            (at.cert_key, certs.cert_pem.as_str()),
            (at.private_key, certs.key_pem.as_str()),
        ];
        let ca = [(at.ca_key, certs.ca_pem.as_str())];
        let fixtures: Vec<Fixture> = vec![
            builders::opaque_secret(ns, at.secret, &leaf).into(),
            builders::config_map(ns, at.ca_config_map, &ca).into(),
        ];
        apply_all(&self.client, &fixtures).await?;
        Ok(certs.cert_pem.into_bytes())
    }
}
