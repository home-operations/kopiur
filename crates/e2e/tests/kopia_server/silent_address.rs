//! An address of the server that refuses connections until a scenario lets it answer.

use super::*;
use k8s_openapi::api::core::v1::Service;

/// A `Service` that selects no pod, so that connecting to it is refused at once.
pub struct SilentAddress(String);

impl SilentAddress {
    /// One per scenario.
    pub async fn create(scene: &Scene) -> Self {
        let name = scene.name("address");
        scene
            .create::<Service>(json!({
                "apiVersion": "v1",
                "kind": "Service",
                "metadata": { "name": name, "namespace": E2E_NAMESPACE },
                "spec": {
                    "selector": { "app": name },
                    "ports": [{ "port": consts::KOPIA_SERVER_PORT }],
                },
            }))
            .await;
        Self(name)
    }

    /// For `backend.kopiaServer.url`. The certificate does not name this host, so it takes
    /// a pinned fingerprint.
    pub fn url(&self) -> String {
        let (name, port) = (&self.0, consts::KOPIA_SERVER_PORT);
        format!("https://{name}.{E2E_NAMESPACE}.svc.cluster.local:{port}")
    }

    /// Lead to the server from now on.
    pub async fn answer(&self, scene: &Scene) {
        let selector = json!({ "spec": { "selector": { "app": consts::KOPIA_SERVER_NAME } } });
        scene
            .merge::<Service>(&self.0, selector)
            .await
            .expect("lead to the server");
    }
}
