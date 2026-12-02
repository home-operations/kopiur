//! Optional kopia **web-UI server** surface for `Repository` / `ClusterRepository`.
//!
//! When `spec.server` is present, the operator runs `kopia server start` in a
//! Deployment and exposes it via a Service so users can browse the repository
//! through kopia's built-in HTML UI. Networking (Ingress/HTTPRoute) is left to the
//! user — only the `Service` is created.
//!
//! ## Security reality (read before changing defaults)
//!
//! By default the server holds a **read-write** repository connection: kopia's UI is
//! full read-write-**delete**, and the server process holds the repository decryption
//! key, so exposing it exposes full mutation of all backups. Consequences encoded here:
//!   * [`ServerAuth`] defaults (when `auth` is omitted) to [`ServerAuth::Generate`] —
//!     never to no-auth.
//!   * the no-auth variant ([`ServerAuth::Insecure`]) carries a mandatory
//!     `acknowledgeInsecure: true`, webhook-rejected otherwise (see `api::validate`).
//!
//! ### Read-only (`readOnly`)
//!
//! [`ServerSpec::read_only`] (and a `Repository` with `spec.mode: ReadOnly`) connects the
//! server's kopia process **read-only** (`kopia repository connect --readonly`), so
//! creating/deleting/altering backups through the UI is rejected by the repository. kopia
//! 0.23 has no server-level read-only *flag*; the guarantee comes from the read-only
//! *connection*, which every later operation on that connection inherits. Two caveats it
//! does **not** remove: the server still holds the decryption key (anyone reaching the UI
//! can still **read and restore** every backup — read-only is not confidentiality), and
//! kopia's UI does not hide the now-non-functional write/delete buttons. The **effective**
//! read-only state is `mode: ReadOnly` OR `readOnly: true`, and is pinned to
//! `status.server.readOnly`.
//!
//! ## Encoding
//!
//! [`ServerAuth`] is an **externally-tagged enum** (the same representation as
//! [`crate::backend::Backend`]), so a value is always exactly one variant and
//! reconcilers `match` it exhaustively. Every variant wraps a struct (never a unit
//! variant — which would serialize as a bare string — and never a bare `bool`).

use crate::common::SecretRef;
use k8s_openapi::api::core::v1::{PodSecurityContext, ResourceRequirements, SecurityContext};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// kopia's default server listen port; the resolved value is pinned to status.
pub const DEFAULT_SERVER_PORT: u16 = 51515;

/// Namespace-agnostic kopia web-UI server configuration; presence of `spec.server` means enabled.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServerSpec {
    /// UI authentication mode; omitted ⇒ [`ServerAuth::Generate`] (never no-auth).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<ServerAuth>,
    /// Connect the server's repository read-only so the UI cannot mutate backups (browse + restore only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    /// How the server is exposed as a Kubernetes `Service`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<ServerService>,
    /// Resource requests/limits for the server pod.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<ResourceRequirements>,
    /// Override the hardened default container security context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_context: Option<SecurityContext>,
    /// Pod-level security context for the server pod (notably `supplementalGroups` for NFS exports).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod_security_context: Option<PodSecurityContext>,
}

/// `ClusterRepository`-only server config; the target `namespace` is required.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClusterServerSpec {
    /// Target namespace for the server Deployment/Service (and generated Secret).
    pub namespace: String,
    /// The shared, namespace-agnostic server configuration (auth/service/resources).
    #[serde(flatten)]
    pub server: ServerSpec,
}

/// UI authentication mode; exactly one variant by construction.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ServerAuth {
    /// The operator mints random UI credentials into an owned `Secret`; the safe default.
    Generate(GenerateAuth),
    /// The user supplies UI credentials via a `Secret` (`name` + the two keys).
    SecretRef(ServerSecretRef),
    /// No UI authentication; requires an explicit `acknowledgeInsecure: true`.
    Insecure(InsecureAuth),
}

impl ServerAuth {
    /// Stable discriminant string for status/metrics/logs.
    pub fn kind_str(&self) -> &'static str {
        match self {
            ServerAuth::Generate(_) => "Generate",
            ServerAuth::SecretRef(_) => "SecretRef",
            ServerAuth::Insecure(_) => "Insecure",
        }
    }
}

/// Payload for [`ServerAuth::Generate`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GenerateAuth {
    /// UI username to provision (default `kopia`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

/// User-supplied UI credentials.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServerSecretRef {
    /// Name of the `Secret` holding the UI credentials.
    pub name: String,
    /// Key within the secret holding the username.
    pub username_key: String,
    /// Key within the secret holding the password.
    pub password_key: String,
}

/// Payload for [`ServerAuth::Insecure`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InsecureAuth {
    /// Must be `true`; the webhook rejects insecure mode otherwise.
    #[serde(default)]
    pub acknowledge_insecure: bool,
}

/// How the kopia server is exposed as a Kubernetes `Service`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServerService {
    /// Service type. Defaults to `ClusterIP` (routing is the user's responsibility).
    #[serde(default)]
    pub r#type: ServiceType,
    /// Listen/Service port. Defaults to [`DEFAULT_SERVER_PORT`] when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default = "default_server_port")]
    pub port: Option<u16>,
    /// Annotations applied to the `Service` — the seam users wire their own
    /// Ingress/LoadBalancer controller onto.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub annotations: BTreeMap<String, String>,
}

/// schemars default for [`ServerService::port`] — [`DEFAULT_SERVER_PORT`]
/// (`51515`), matching `resolved_port`'s absent→CONST resolution. Returns the
/// field's `Option` type so schemars 1 emits the schema `default:`.
fn default_server_port() -> Option<u16> {
    Some(DEFAULT_SERVER_PORT)
}

impl ServerService {
    /// The effective Service/listen port (`port` or [`DEFAULT_SERVER_PORT`]).
    pub fn resolved_port(&self) -> u16 {
        self.port.unwrap_or(DEFAULT_SERVER_PORT)
    }
}

/// Kubernetes `Service.spec.type`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum ServiceType {
    /// In-cluster only (default); routing to the outside is the user's job.
    #[default]
    ClusterIP,
    /// Exposed on each node's IP at a static port.
    NodePort,
    /// Provisioned through the cloud/load-balancer controller.
    LoadBalancer,
}

impl ServiceType {
    /// The Kubernetes `Service.spec.type` string.
    pub fn as_str(&self) -> &'static str {
        match self {
            ServiceType::ClusterIP => "ClusterIP",
            ServiceType::NodePort => "NodePort",
            ServiceType::LoadBalancer => "LoadBalancer",
        }
    }
}

/// Status block for the kopia server, pinned by the reconciler; never carries a password.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServerStatus {
    /// In-cluster endpoint, `<service>.<namespace>.svc:<port>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Namespace the server objects were last applied to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Resolved auth mode discriminant (`Generate`/`SecretRef`/`Insecure`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_mode: Option<String>,
    /// Effective read-only state of the served connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    /// For `Generate` mode: the operator-owned Secret holding the UI credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_secret_ref: Option<SecretRef>,
}

#[cfg(test)]
mod tests;
