//! Flag tables for Storage-backend subcommands (`… filesystem`, `… s3`, …).

use super::*;

pub(in crate::kopia_flags) const STORAGE_FILESYSTEM: &[FlagSpec] = &[
    modeled("path", V, "Repository:spec.backend.filesystem.path"),
    unmodeled(
        "owner-uid",
        V,
        "repository files are owned by the mover's runAsUser",
    ),
    unmodeled(
        "owner-gid",
        V,
        "repository files are owned by the mover's runAsGroup",
    ),
    unmodeled("file-mode", V, "kopia's default 0600"),
    unmodeled("dir-mode", V, "kopia's default 0700"),
    unmodeled("flat", B, FLAT),
    modeled("max-download-speed", V, SPEED_DOWN),
    modeled("max-upload-speed", V, SPEED_UP),
];

pub(in crate::kopia_flags) const STORAGE_S3: &[FlagSpec] = &[
    modeled("bucket", V, "Repository:spec.backend.s3.bucket"),
    modeled("endpoint", V, "Repository:spec.backend.s3.endpoint"),
    modeled("region", V, "Repository:spec.backend.s3.region"),
    owned("access-key", V, CREDS_ENV),
    owned("secret-access-key", V, CREDS_ENV),
    owned("session-token", V, CREDS_ENV),
    modeled("prefix", V, "Repository:spec.backend.s3.prefix"),
    modeled(
        "disable-tls",
        B,
        "Repository:spec.backend.s3.tls.disableTls",
    ),
    modeled(
        "disable-tls-verification",
        B,
        "Repository:spec.backend.s3.tls.insecureSkipVerify",
    ),
    modeled("max-download-speed", V, SPEED_DOWN),
    modeled("max-upload-speed", V, SPEED_UP),
    unmodeled("point-in-time", V, POINT_IN_TIME),
    modeled(
        "root-ca-pem-base64",
        V,
        "Repository:spec.backend.s3.tls.caBundleRef",
    ),
    rejected(
        "root-ca-pem-path",
        V,
        "names a file that does not exist in the mover image",
        Some("Repository:spec.backend.s3.tls.caBundleRef"),
    ),
];

pub(in crate::kopia_flags) const STORAGE_AZURE: &[FlagSpec] = &[
    modeled("container", V, "Repository:spec.backend.azure.container"),
    modeled(
        "storage-account",
        V,
        "Repository:spec.backend.azure.storageAccount",
    ),
    owned("storage-key", V, CREDS_ENV),
    unmodeled(
        "storage-domain",
        V,
        "sovereign-cloud storage domain; settable as AZURE_STORAGE_DOMAIN in the auth Secret",
    ),
    owned("sas-token", V, CREDS_ENV),
    modeled("prefix", V, "Repository:spec.backend.azure.prefix"),
    owned("tenant-id", V, CREDS_ENV),
    owned("client-id", V, CREDS_ENV),
    owned("client-secret", V, CREDS_ENV),
    owned("client-cert", V, CREDS_ENV),
    owned(
        "azure-federated-token-file",
        V,
        "projected by the workload-identity webhook from \
         spec.backend.azure.auth.workloadIdentity",
    ),
    modeled("max-download-speed", V, SPEED_DOWN),
    modeled("max-upload-speed", V, SPEED_UP),
    unmodeled("point-in-time", V, POINT_IN_TIME),
];

pub(in crate::kopia_flags) const STORAGE_GCS: &[FlagSpec] = &[
    modeled("bucket", V, "Repository:spec.backend.gcs.bucket"),
    modeled("prefix", V, "Repository:spec.backend.gcs.prefix"),
    unmodeled(
        "read-only",
        B,
        "requests a read-only OAuth scope; Kopiur's read-only connections use kopia's \
         client read-only bit instead",
    ),
    owned(
        "credentials-file",
        V,
        "mounted from spec.backend.gcs.auth's Secret",
    ),
    rejected("embed-credentials", B, EMBED, None),
    modeled("max-download-speed", V, SPEED_DOWN),
    modeled("max-upload-speed", V, SPEED_UP),
    unmodeled("point-in-time", V, POINT_IN_TIME),
];

pub(in crate::kopia_flags) const STORAGE_B2: &[FlagSpec] = &[
    modeled("bucket", V, "Repository:spec.backend.b2.bucket"),
    owned("key-id", V, CREDS_ENV),
    owned("key", V, CREDS_ENV),
    modeled("prefix", V, "Repository:spec.backend.b2.prefix"),
    modeled("max-download-speed", V, SPEED_DOWN),
    modeled("max-upload-speed", V, SPEED_UP),
];

pub(in crate::kopia_flags) const STORAGE_SFTP: &[FlagSpec] = &[
    modeled("path", V, "Repository:spec.backend.sftp.path"),
    modeled("host", V, "Repository:spec.backend.sftp.host"),
    modeled("port", V, "Repository:spec.backend.sftp.port"),
    modeled("username", V, "Repository:spec.backend.sftp.username"),
    owned("sftp-password", V, CREDS_ENV),
    owned("keyfile", V, "mounted from spec.backend.sftp.auth's Secret"),
    owned("key-data", V, CREDS_ENV),
    owned(
        "known-hosts",
        V,
        "mounted from spec.backend.sftp.auth's Secret",
    ),
    owned("known-hosts-data", V, CREDS_ENV),
    rejected("embed-credentials", B, EMBED, None),
    rejected(
        "external",
        B,
        "the mover image ships no ssh client; Kopiur uses kopia's built-in SFTP",
        None,
    ),
    rejected(
        "ssh-command",
        V,
        "the mover image ships no ssh client; Kopiur uses kopia's built-in SFTP",
        None,
    ),
    rejected(
        "ssh-args",
        V,
        "the mover image ships no ssh client; Kopiur uses kopia's built-in SFTP",
        None,
    ),
    unmodeled("flat", B, FLAT),
    modeled("max-download-speed", V, SPEED_DOWN),
    modeled("max-upload-speed", V, SPEED_UP),
];

pub(in crate::kopia_flags) const STORAGE_WEBDAV: &[FlagSpec] = &[
    modeled("url", V, "Repository:spec.backend.webDav.url"),
    unmodeled("flat", B, FLAT),
    owned("webdav-username", V, CREDS_ENV),
    owned("webdav-password", V, CREDS_ENV),
    unmodeled(
        "atomic-writes",
        B,
        "a server-capability claim; kopia's default does not assume atomic writes",
    ),
    modeled("max-download-speed", V, SPEED_DOWN),
    modeled("max-upload-speed", V, SPEED_UP),
];

pub(in crate::kopia_flags) const STORAGE_RCLONE: &[FlagSpec] = &[
    modeled(
        "remote-path",
        V,
        "Repository:spec.backend.rclone.remotePath",
    ),
    unmodeled("flat", B, FLAT),
    owned(
        "rclone-exe",
        V,
        "the rclone binary shipped in the mover image",
    ),
    owned(
        "rclone-args",
        V,
        "Kopiur passes `--config` pointing at the mounted spec.backend.rclone.configSecretRef",
    ),
    unmodeled(
        "rclone-env",
        V,
        "extra environment for rclone; the config Secret carries rclone's settings",
    ),
    rejected("embed-rclone-config", V, EMBED, None),
    unmodeled(
        "atomic-writes",
        B,
        "a provider-capability claim; kopia's default does not assume atomic writes",
    ),
    modeled(
        "rclone-startup-timeout",
        V,
        "Repository:spec.backend.rclone.startupTimeout",
    ),
    modeled("max-download-speed", V, SPEED_DOWN),
    modeled("max-upload-speed", V, SPEED_UP),
];

pub(in crate::kopia_flags) const STORAGE_GDRIVE: &[FlagSpec] = &[
    modeled("folder-id", V, "Repository:spec.backend.gdrive.folderId"),
    unmodeled(
        "read-only",
        B,
        "requests a read-only OAuth scope; Kopiur's read-only connections use kopia's \
         client read-only bit instead",
    ),
    owned(
        "credentials-file",
        V,
        "mounted from spec.backend.gdrive.credentialsSecretRef",
    ),
    rejected("embed-credentials", B, EMBED, None),
    modeled("max-download-speed", V, SPEED_DOWN),
    modeled("max-upload-speed", V, SPEED_UP),
];

pub(in crate::kopia_flags) const STORAGE_FROM_CONFIG: &[FlagSpec] = &[
    owned(
        "file",
        V,
        "only used to reconnect from a config Kopiur itself wrote",
    ),
    owned(
        "token",
        V,
        "only used to reconnect from a token Kopiur itself minted",
    ),
    owned(
        "token-file",
        V,
        "only used to reconnect from a token Kopiur itself minted",
    ),
    owned(
        "token-stdin",
        B,
        "only used to reconnect from a token Kopiur itself minted",
    ),
];

pub(in crate::kopia_flags) const STORAGE_SERVER: &[FlagSpec] = &[
    owned(
        "url",
        V,
        "browse sessions connect to the repository server Kopiur runs for spec.server",
    ),
    owned(
        "server-cert-fingerprint",
        V,
        "pinned by Kopiur for the repository server it runs",
    ),
];
