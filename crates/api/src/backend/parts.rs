//! [`DirectParts`]: one borrowed view of the storage settings, shared by [`Backend`] and [`DirectBackend`].
//!
//! The two enums carry the same storage backends, so every "what does this
//! backend have" question is answered here once and both delegate. Each match is
//! exhaustive: a new storage backend cannot compile until every answer is given.

use super::*;
use crate::common::ConfigMapKeyRef;
use crate::creds::WorkloadIdentityCloud;

/// The borrowed settings of any [`Backend`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum BackendParts<'a> {
    /// kopia opens the storage itself.
    Direct(DirectParts<'a>),
    /// See [`Backend::KopiaServer`].
    Server(&'a KopiaServerBackend),
}

/// The borrowed settings of a storage backend kopia opens itself.
#[derive(Clone, Copy, Debug)]
pub(crate) enum DirectParts<'a> {
    /// See [`Backend::S3`].
    S3(&'a S3Backend),
    /// See [`Backend::Azure`].
    Azure(&'a AzureBackend),
    /// See [`Backend::Gcs`].
    Gcs(&'a GcsBackend),
    /// See [`Backend::B2`].
    B2(&'a B2Backend),
    /// See [`Backend::Filesystem`].
    Filesystem(&'a FilesystemBackend),
    /// See [`Backend::Sftp`].
    Sftp(&'a SftpBackend),
    /// See [`Backend::WebDav`].
    WebDav(&'a WebDavBackend),
    /// See [`Backend::Rclone`].
    Rclone(&'a RcloneBackend),
    /// See [`Backend::Gdrive`].
    Gdrive(&'a GdriveBackend),
}

impl<'a> DirectParts<'a> {
    /// Clone the settings into an owned [`DirectBackend`].
    pub(super) fn to_owned_backend(self) -> DirectBackend {
        match self {
            Self::S3(b) => DirectBackend::S3(b.clone()),
            Self::Azure(b) => DirectBackend::Azure(b.clone()),
            Self::Gcs(b) => DirectBackend::Gcs(b.clone()),
            Self::B2(b) => DirectBackend::B2(b.clone()),
            Self::Filesystem(b) => DirectBackend::Filesystem(b.clone()),
            Self::Sftp(b) => DirectBackend::Sftp(b.clone()),
            Self::WebDav(b) => DirectBackend::WebDav(b.clone()),
            Self::Rclone(b) => DirectBackend::Rclone(b.clone()),
            Self::Gdrive(b) => DirectBackend::Gdrive(b.clone()),
        }
    }

    /// See [`Backend::kind_str`].
    pub(crate) fn kind_str(self) -> &'static str {
        match self {
            Self::S3(_) => "S3",
            Self::Azure(_) => "Azure",
            Self::Gcs(_) => "Gcs",
            Self::B2(_) => "B2",
            Self::Filesystem(_) => "Filesystem",
            Self::Sftp(_) => "Sftp",
            Self::WebDav(_) => "WebDav",
            Self::Rclone(_) => "Rclone",
            Self::Gdrive(_) => "Gdrive",
        }
    }

    /// The filesystem settings, or `None` for every networked store.
    pub(crate) fn filesystem(self) -> Option<&'a FilesystemBackend> {
        match self {
            Self::Filesystem(fs) => Some(fs),
            Self::S3(_)
            | Self::Azure(_)
            | Self::Gcs(_)
            | Self::B2(_)
            | Self::Sftp(_)
            | Self::WebDav(_)
            | Self::Rclone(_)
            | Self::Gdrive(_) => None,
        }
    }

    /// See [`Backend::in_process_filesystem`].
    pub(super) fn in_process_filesystem(self) -> Option<&'a FilesystemBackend> {
        self.filesystem().filter(|fs| fs.volume.is_none())
    }

    /// See [`crate::creds::backend_auth_secret_ref`].
    pub(super) fn auth_secret_ref(self) -> Option<&'a SecretRef> {
        match self {
            Self::S3(b) => b.auth.as_ref().and_then(|a| a.secret_ref.as_ref()),
            Self::Azure(b) => b.auth.as_ref().and_then(|a| a.secret_ref.as_ref()),
            Self::Gcs(b) => b.auth.as_ref().and_then(|a| a.secret_ref.as_ref()),
            Self::B2(b) => b.auth.as_ref().and_then(|a| a.secret_ref.as_ref()),
            Self::Sftp(b) => b.auth.as_ref().and_then(|a| a.secret_ref.as_ref()),
            Self::WebDav(b) => b.auth.as_ref().and_then(|a| a.secret_ref.as_ref()),
            Self::Rclone(b) => b.config_secret_ref.as_ref(),
            Self::Gdrive(b) => b.credentials_secret_ref.as_ref(),
            Self::Filesystem(_) => None,
        }
    }

    /// See [`crate::creds::backend_workload_identity`].
    pub(super) fn workload_identity(self) -> Option<(&'a WorkloadIdentity, WorkloadIdentityCloud)> {
        let (auth, cloud) = match self {
            Self::S3(b) => (b.auth.as_ref(), WorkloadIdentityCloud::S3),
            Self::Azure(b) => (b.auth.as_ref(), WorkloadIdentityCloud::Azure),
            Self::Gcs(b) => (b.auth.as_ref(), WorkloadIdentityCloud::Gcs),
            Self::B2(_)
            | Self::Sftp(_)
            | Self::WebDav(_)
            | Self::Rclone(_)
            | Self::Gdrive(_)
            | Self::Filesystem(_) => return None,
        };
        auth.and_then(|a| a.workload_identity.as_ref())
            .map(|wi| (wi, cloud))
    }

    /// The cloud whose *ambient* credential chain would pick up this backend's
    /// static keys if both ran in one pod.
    ///
    /// S3 and Azure keys arrive as environment variables those chains read
    /// first. GCS keys travel as a `--credentials-file` path, never ambient
    /// env, so they cannot leak into the ADC chain; the rest have no such chain.
    pub(crate) fn ambient_key_cloud(self) -> Option<WorkloadIdentityCloud> {
        match self {
            Self::S3(_) => Some(WorkloadIdentityCloud::S3),
            Self::Azure(_) => Some(WorkloadIdentityCloud::Azure),
            Self::Gcs(_)
            | Self::B2(_)
            | Self::Filesystem(_)
            | Self::Sftp(_)
            | Self::WebDav(_)
            | Self::Rclone(_)
            | Self::Gdrive(_) => None,
        }
    }

    /// See [`Backend::tls_ca_bundle_ref`].
    pub(super) fn tls_ca_bundle_ref(self) -> Option<&'a ConfigMapKeyRef> {
        match self {
            Self::S3(b) => b.tls.as_ref().and_then(|t| t.ca_bundle_ref.as_ref()),
            Self::Azure(_)
            | Self::Gcs(_)
            | Self::B2(_)
            | Self::Filesystem(_)
            | Self::Sftp(_)
            | Self::WebDav(_)
            | Self::Rclone(_)
            | Self::Gdrive(_) => None,
        }
    }
}
