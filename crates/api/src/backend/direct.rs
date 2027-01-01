//! [`DirectBackend`]: the storage kopia opens itself, and [`BackendRef`], which
//! separates that from a repository reached through a kopia server.

use super::*;
use crate::common::ConfigMapKeyRef;
use crate::creds::WorkloadIdentityCloud;

/// A storage backend kopia opens directly, with the same wire form as [`Backend`].
///
/// Used wherever a kopia repository server makes no sense: a place to copy blobs
/// to or from. A field of this type rejects `kopiaServer` in its CRD schema, so
/// no code behind it has to.
///
/// ```
/// use kopiur_api::backend::{Backend, BackendRef, DirectBackend};
///
/// let direct: DirectBackend = serde_json::from_value(serde_json::json!({
///     "s3": { "bucket": "mirror" }
/// }))
/// .unwrap();
/// assert_eq!(direct.kind_str(), "S3");
/// // Lossless both ways.
/// let backend = Backend::from(direct.clone());
/// assert_eq!(backend.split(), BackendRef::Direct(direct));
/// ```
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum DirectBackend {
    /// Amazon S3 or any S3-compatible object store (MinIO, RustFS, Ceph RGW, …).
    S3(S3Backend),
    /// Azure Blob Storage.
    Azure(AzureBackend),
    /// Google Cloud Storage.
    Gcs(GcsBackend),
    /// Backblaze B2.
    B2(B2Backend),
    /// A local filesystem path, backed by a PVC the operator mounts into the mover.
    Filesystem(FilesystemBackend),
    /// SFTP server.
    Sftp(SftpBackend),
    /// WebDAV endpoint.
    WebDav(WebDavBackend),
    /// Any rclone remote (kopia shells out to `rclone`), broadening reach to
    /// providers without a native kopia backend.
    Rclone(RcloneBackend),
    /// Google Drive via kopia's native `gdrive` provider (service-account JSON).
    /// kopia marks this provider experimental / not maintained, and a native
    /// gdrive repository is not interchangeable with an rclone-backed Drive remote.
    Gdrive(GdriveBackend),
}

/// Which way a [`Backend`] reaches its repository. Returned by [`Backend::split`].
// Returned by value and matched at once, never stored, so the size is harmless
// and a `Box` would only add an allocation.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackendRef<'a> {
    /// kopia opens the storage itself.
    Direct(DirectBackend),
    /// kopia logs in to a repository server that owns the storage.
    Server(&'a KopiaServerBackend),
}

impl DirectBackend {
    pub(crate) fn parts(&self) -> DirectParts<'_> {
        match self {
            Self::S3(b) => DirectParts::S3(b),
            Self::Azure(b) => DirectParts::Azure(b),
            Self::Gcs(b) => DirectParts::Gcs(b),
            Self::B2(b) => DirectParts::B2(b),
            Self::Filesystem(b) => DirectParts::Filesystem(b),
            Self::Sftp(b) => DirectParts::Sftp(b),
            Self::WebDav(b) => DirectParts::WebDav(b),
            Self::Rclone(b) => DirectParts::Rclone(b),
            Self::Gdrive(b) => DirectParts::Gdrive(b),
        }
    }

    /// The variant's PascalCase name; the same string [`Backend::kind_str`] gives.
    pub fn kind_str(&self) -> &'static str {
        self.parts().kind_str()
    }

    /// The filesystem settings, or `None` for every networked store.
    pub fn filesystem(&self) -> Option<&FilesystemBackend> {
        self.parts().filesystem()
    }

    /// See [`Backend::in_process_filesystem`].
    pub fn in_process_filesystem(&self) -> Option<&FilesystemBackend> {
        self.parts().in_process_filesystem()
    }

    /// See [`Backend::connects_in_process`].
    pub fn connects_in_process(&self) -> bool {
        self.in_process_filesystem().is_some()
    }

    /// The Secret holding the storage credentials, if the backend names one.
    /// Never the repository password.
    pub fn auth_secret_ref(&self) -> Option<&SecretRef> {
        self.parts().auth_secret_ref()
    }

    /// The workload-identity binding, if any, with its cloud.
    pub fn workload_identity(&self) -> Option<(&WorkloadIdentity, WorkloadIdentityCloud)> {
        self.parts().workload_identity()
    }

    /// The `tls.caBundleRef` ConfigMap key, if the backend has one.
    pub fn tls_ca_bundle_ref(&self) -> Option<&ConfigMapKeyRef> {
        self.parts().tls_ca_bundle_ref()
    }
}

impl From<DirectBackend> for Backend {
    fn from(b: DirectBackend) -> Self {
        match b {
            DirectBackend::S3(b) => Self::S3(b),
            DirectBackend::Azure(b) => Self::Azure(b),
            DirectBackend::Gcs(b) => Self::Gcs(b),
            DirectBackend::B2(b) => Self::B2(b),
            DirectBackend::Filesystem(b) => Self::Filesystem(b),
            DirectBackend::Sftp(b) => Self::Sftp(b),
            DirectBackend::WebDav(b) => Self::WebDav(b),
            DirectBackend::Rclone(b) => Self::Rclone(b),
            DirectBackend::Gdrive(b) => Self::Gdrive(b),
        }
    }
}

#[cfg(test)]
mod tests;
