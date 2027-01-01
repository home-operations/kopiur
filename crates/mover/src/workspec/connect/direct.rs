//! [`DirectConnect`]: storage kopia opens itself, and its mapping onto the kopia
//! client's `ConnectSpec`.

use serde::{Deserialize, Serialize};

/// Storage kopia opens itself. Externally tagged: exactly one backend.
///
/// What needs the storage (maintenance, `sync-to`, seeding, serving the UI) carries
/// this rather than a [`RepositoryConnect`](super::RepositoryConnect), so it cannot be
/// handed a kopia server.
///
/// This mirrors `kopiur_kopia::ConnectSpec` but is a *serializable* wire type
/// (the kopia client's `ConnectSpec` is intentionally not serde). The mover
/// converts one to the other. Credentials are NOT here: they arrive as env vars
/// (mounted Secret) so they never land in a ConfigMap.
///
/// The variants mirror the CRD `DirectBackend` kinds one-to-one, so the
/// controller's `DirectBackend -> DirectConnect` map is exhaustive (a new backend
/// cannot compile until it is wired through to the mover).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum DirectConnect {
    /// Filesystem backend at a path.
    Filesystem {
        /// Absolute path to the repository root.
        path: String,
    },
    /// S3-compatible backend.
    S3 {
        /// Bucket name.
        bucket: String,
        /// Optional custom endpoint.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        endpoint: Option<String>,
        /// Optional key prefix.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix: Option<String>,
        /// Optional region.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        region: Option<String>,
        /// Talk plain HTTP (`--disable-tls`) for HTTP-only endpoints.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        disable_tls: bool,
        /// Skip TLS certificate verification (`--disable-tls-verification`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        disable_tls_verification: bool,
        /// PEM CA bundle content (not a reference) used to verify the
        /// endpoint's certificate. The controller resolves the CRD's
        /// `tls.caBundleRef` ConfigMap at Job-build time and inlines the PEM
        /// here, so the mover needs no ConfigMap access, no extra mounts, and
        /// no per-namespace bundle copies — a CA certificate is public key
        /// material, safe on the wire. Reaches kopia as
        /// `--root-ca-pem-base64` (see `ConnectSpec::S3::root_ca_pem`).
        /// Omitted when absent, so work specs written before this field parse.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ca_bundle_pem: Option<String>,
        /// Authenticate via the ambient AWS credential chain (workload identity:
        /// IRSA / EKS Pod Identity) instead of static keys from the env. Defaults
        /// to `false` and is omitted from the wire when false, so work-spec
        /// ConfigMaps written before this field existed still parse.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ambient_credentials: bool,
    },
    /// Azure Blob Storage backend.
    Azure {
        /// Blob container name.
        container: String,
        /// Storage account name (when not supplied via env).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        storage_account: Option<String>,
        /// Optional object prefix.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix: Option<String>,
    },
    /// Google Cloud Storage backend.
    Gcs {
        /// Bucket name.
        bucket: String,
        /// Optional object prefix.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix: Option<String>,
    },
    /// Backblaze B2 backend.
    B2 {
        /// Bucket name.
        bucket: String,
        /// Optional object prefix.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix: Option<String>,
    },
    /// SFTP/SSH backend.
    Sftp {
        /// Server hostname.
        host: String,
        /// Path to the repository on the server.
        path: String,
        /// Server port (defaults to 22 when absent).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<u16>,
        /// SSH username.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        username: Option<String>,
        /// Path to a private key file inside the mover pod.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        keyfile: Option<String>,
    },
    /// WebDAV backend.
    WebDav {
        /// WebDAV server URL.
        url: String,
    },
    /// Rclone backend.
    Rclone {
        /// Rclone `remote:path`.
        remote_path: String,
        /// Go-duration for kopia's `--rclone-startup-timeout`; `None` leaves
        /// kopia's default (`15s`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        startup_timeout: Option<String>,
    },
    /// Google Drive backend (kopia native `gdrive`).
    Gdrive {
        /// Drive folder id that holds the repository.
        folder_id: String,
    },
}

impl DirectConnect {
    /// Stable backend discriminant for logging. Exhaustive: a new backend
    /// variant fails to compile until handled.
    pub fn kind_str(&self) -> &'static str {
        match self {
            DirectConnect::Filesystem { .. } => "Filesystem",
            DirectConnect::S3 { .. } => "S3",
            DirectConnect::Azure { .. } => "Azure",
            DirectConnect::Gcs { .. } => "Gcs",
            DirectConnect::B2 { .. } => "B2",
            DirectConnect::Sftp { .. } => "Sftp",
            DirectConnect::WebDav { .. } => "WebDav",
            DirectConnect::Rclone { .. } => "Rclone",
            DirectConnect::Gdrive { .. } => "Gdrive",
        }
    }

    /// Convert to the kopia client's connect spec. Exhaustive: a new backend
    /// variant fails to compile until handled.
    ///
    /// ```
    /// use kopiur_mover::workspec::DirectConnect;
    /// use kopiur_kopia::ConnectSpec;
    ///
    /// let wire = DirectConnect::Filesystem { path: "/repo".into() };
    /// assert_eq!(wire.kind_str(), "Filesystem");
    /// assert_eq!(
    ///     wire.to_connect_spec(),
    ///     ConnectSpec::Filesystem { path: "/repo".into() },
    /// );
    /// ```
    pub fn to_connect_spec(&self) -> kopiur_kopia::ConnectSpec {
        use kopiur_kopia::ConnectSpec;
        match self {
            DirectConnect::Filesystem { path } => ConnectSpec::Filesystem { path: path.into() },
            DirectConnect::S3 {
                bucket,
                endpoint,
                prefix,
                region,
                disable_tls,
                disable_tls_verification,
                ca_bundle_pem,
                ambient_credentials,
            } => ConnectSpec::S3 {
                bucket: bucket.clone(),
                endpoint: endpoint.clone(),
                prefix: prefix.clone(),
                region: region.clone(),
                disable_tls: *disable_tls,
                disable_tls_verification: *disable_tls_verification,
                root_ca_pem: ca_bundle_pem.clone(),
                ambient_credentials: *ambient_credentials,
            },
            DirectConnect::Azure {
                container,
                storage_account,
                prefix,
            } => ConnectSpec::Azure {
                container: container.clone(),
                storage_account: storage_account.clone(),
                prefix: prefix.clone(),
            },
            DirectConnect::Gcs { bucket, prefix } => ConnectSpec::Gcs {
                bucket: bucket.clone(),
                prefix: prefix.clone(),
                // The service-account JSON path is materialized by the mover from
                // the credentials Secret at runtime (see `crate::credentials`).
                credentials_file: None,
            },
            DirectConnect::B2 { bucket, prefix } => ConnectSpec::B2 {
                bucket: bucket.clone(),
                prefix: prefix.clone(),
            },
            DirectConnect::Sftp {
                host,
                path,
                port,
                username,
                keyfile,
            } => ConnectSpec::Sftp {
                host: host.clone(),
                path: path.clone(),
                port: *port,
                username: username.clone(),
                keyfile: keyfile.clone(),
                // keyfile/known_hosts are materialized by the mover from the
                // credentials Secret at runtime (see `crate::credentials`).
                known_hosts: None,
            },
            DirectConnect::WebDav { url } => ConnectSpec::WebDav { url: url.clone() },
            DirectConnect::Rclone {
                remote_path,
                startup_timeout,
            } => ConnectSpec::Rclone {
                remote_path: remote_path.clone(),
                // rclone.conf is materialized by the mover from the config Secret
                // at runtime (see `crate::credentials`).
                config_file: None,
                startup_timeout: startup_timeout.clone(),
            },
            DirectConnect::Gdrive { folder_id } => ConnectSpec::Gdrive {
                folder_id: folder_id.clone(),
                // The service-account JSON path is materialized by the mover from
                // the credentials Secret at runtime (see `crate::credentials`).
                credentials_file: None,
            },
        }
    }
}
