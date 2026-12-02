//! The builders' resolved inputs ([`ServerBuildInputs`]), the spec hash that
//! detects drift, and the mover-side server work spec.

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::{PodSecurityContext, ResourceRequirements, SecurityContext};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, OwnerReference};
use kopiur_mover::serve::{ServerAuthSpec, ServerWorkSpec};
use kopiur_mover::workspec::RepositoryConnect;

use super::layout::object_labels;

/// The repo PVC mount for a filesystem-backend server (the long-lived server holds
/// the repository volume RW; it MUST be ReadWriteMany so it co-mounts with movers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PvcMount {
    /// The PVC `claim_name`.
    pub claim_name: String,
    /// Where the repo volume is mounted in the server container.
    pub mount_path: String,
    /// Whether the mount is read-only (always `false` for the server's repo PVC).
    pub read_only: bool,
}

/// How a filesystem-backend server mounts its repository volume. Externally mirrors
/// [`kopiur_api::backend::RepoVolume`]; matched exhaustively so a new volume kind
/// cannot compile until the server builder handles it (ADR §5.5). Object-store
/// backends have no repo volume (`None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerRepoVolume {
    /// A `PersistentVolumeClaim` (must be ReadWriteMany — verified at reconcile).
    Pvc(PvcMount),
    /// An inline NFS export mounted directly (multi-writer by nature, so no RWX
    /// access-mode check applies).
    Nfs {
        /// NFS server hostname or IP.
        server: String,
        /// Exported path on the NFS server.
        path: String,
        /// Where the export is mounted in the server container (the repo `path`).
        mount_path: String,
    },
}

/// Resolved UI authentication: either a username + the Secret key holding the
/// password (env-injected, never on the controller-issued argv), or no auth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedAuth {
    /// Password auth: `username` goes to the work spec (→ `--server-username`); the
    /// password is read from `password_secret[password_key]` as an env var.
    Password {
        /// HTTP basic-auth username for the UI (`--server-username`).
        username: String,
        /// Secret holding the UI password (env-injected, never on argv).
        password_secret: String,
        /// Key within `password_secret` holding the password.
        password_key: String,
    },
    /// No UI auth (`--without-password`). Only reachable via the acknowledged
    /// insecure mode.
    None,
}

/// All inputs needed to build a repository's server objects.
pub struct ServerBuildInputs<'a> {
    /// Owning repository name (drives object names + the instance label).
    pub instance: &'a str,
    /// Target namespace for all objects.
    pub namespace: &'a str,
    /// Owner reference (the namespaced `Repository` case). `None` for
    /// `ClusterRepository` (cluster-scoped owners can't own namespaced objects).
    pub owner: Option<OwnerReference>,
    /// Back-reference labels (cluster-repository name/UID) for the watch+cleanup
    /// path; empty for the namespaced `Repository` case.
    pub extra_labels: BTreeMap<String, String>,
    /// Mover image (carries the kopia binary + embedded UI).
    pub image: &'a str,
    /// Image pull policy (e.g. `IfNotPresent` for a kind-loaded image).
    pub image_pull_policy: Option<&'a str>,
    /// `imagePullSecrets` (Secret names) for the server pod — the same list the
    /// mover Jobs get (#579). Empty renders none.
    pub image_pull_secrets: &'a [k8s_openapi::api::core::v1::LocalObjectReference],
    /// ServiceAccount for the server pod (it never PATCHes CR status, so a minimal
    /// SA suffices; `None` uses the namespace default).
    pub service_account: Option<&'a str>,
    /// How the server connects to the repository.
    pub repository: RepositoryConnect,
    /// Connect the repository read-only (no UI mutation). The **effective** value
    /// (`spec.mode: ReadOnly` OR `spec.server.readOnly`), resolved by the reconciler.
    pub read_only: bool,
    /// Listen/Service port.
    pub port: u16,
    /// Service type string (`ClusterIP`/`NodePort`/`LoadBalancer`).
    pub service_type: &'a str,
    /// Service annotations (the seam for the user's ingress/LB controller).
    pub service_annotations: BTreeMap<String, String>,
    /// Resolved auth.
    pub auth: ResolvedAuth,
    /// Repository credential Secrets (`KOPIA_PASSWORD` + backend keys), env-injected
    /// via one `envFrom` entry each, password-first — the same contract as the mover
    /// Job ([`crate::jobs::MoverJobInputs::creds_secrets`]). Never empty (the
    /// encryption password Secret always exists). Injecting only the encryption
    /// Secret used to drop a split layout's backend keys entirely (#416).
    pub creds_secrets: Vec<crate::jobs::CredsEnvFrom>,
    /// Whether the backend federates via **Azure** workload identity, in which case
    /// the pod template must carry the azure-workload-identity opt-in label — the
    /// Azure webhook only injects the credential env into labeled pods (same
    /// contract as mover Jobs, [`crate::io::MoverRunIdentity::decorate_labels`]).
    pub azure_workload_identity: bool,
    /// The repo volume for the filesystem backend (PVC must be ReadWriteMany, or an
    /// inline NFS export), mounted RW. `None` for object-store backends.
    pub repo_volume: Option<ServerRepoVolume>,
    /// Optional resource requests/limits.
    pub resources: Option<ResourceRequirements>,
    /// Optional security-context override (defaults to the hardened context).
    pub security_context: Option<SecurityContext>,
    /// Optional pod-level security-context override, overlaid on the hardened pod
    /// base (`fsGroup`). Carries `supplementalGroups` so the server can write a
    /// group-owned NFS/RWX filesystem backend (`fsGroup` is a no-op on NFS).
    pub pod_security_context: Option<PodSecurityContext>,
}

impl ServerBuildInputs<'_> {
    pub(super) fn meta(&self, name: &str) -> ObjectMeta {
        ObjectMeta {
            name: Some(name.to_string()),
            namespace: Some(self.namespace.to_string()),
            labels: Some(object_labels(self.instance, &self.extra_labels)),
            owner_references: self.owner.clone().map(|o| vec![o]),
            ..Default::default()
        }
    }
}

/// Short, deterministic hash of the serialized [`ServerWorkSpec`] these inputs
/// produce — the value of [`crate::consts::SERVER_SPEC_HASH_ANNOTATION`] on the
/// Deployment's pod template. Same spec ⇒ same hash (the SSA apply stays a
/// no-op); any spec change ⇒ a new hash ⇒ the pod template differs ⇒ the
/// Deployment rolls and the server re-reads its ConfigMap.
pub fn server_spec_hash(inputs: &ServerBuildInputs<'_>) -> String {
    // `ServerWorkSpec` is a plain data struct (string-keyed, no non-string map
    // keys), so serialization cannot fail in practice; the fallback hashes a
    // stable sentinel rather than panicking inside a pure builder.
    let json = serde_json::to_string(&build_server_work_spec(inputs)).unwrap_or_default();
    crate::naming::short_hash(&json)
}

/// Build the server work spec the mover `serve` entrypoint consumes.
pub fn build_server_work_spec(inputs: &ServerBuildInputs<'_>) -> ServerWorkSpec {
    ServerWorkSpec {
        version: 1,
        repository: inputs.repository.clone(),
        listen_port: inputs.port,
        auth: match &inputs.auth {
            ResolvedAuth::Password { username, .. } => ServerAuthSpec::Password {
                username: username.clone(),
            },
            ResolvedAuth::None => ServerAuthSpec::None {},
        },
        ui: true,
        read_only: inputs.read_only,
    }
}
