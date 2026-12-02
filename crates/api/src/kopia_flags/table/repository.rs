//! Flag tables for `kopia repository …` commands and the connection flags they share.

use super::*;

/// The connection flags kopia repeats on `repository connect`, `repository
/// create` and `server start`.
pub(in crate::kopia_flags) const CONNECT_COMMON: &[FlagSpec] = &[
    owned(
        "cache-directory",
        V,
        "the cache lives on the volume Kopiur mounts (KOPIA_CACHE_DIRECTORY)",
    ),
    modeled(
        "content-cache-size-mb",
        V,
        "Repository:spec.moverDefaults.cache.contentCacheSize",
    ),
    unmodeled(
        "content-cache-size-limit-mb",
        V,
        "hard cap above the soft content-cache budget; the soft budget is sized to fit \
         the cache volume",
    ),
    unmodeled(
        "content-min-sweep-age",
        V,
        "minimum age before a content-cache item may be evicted",
    ),
    modeled(
        "metadata-cache-size-mb",
        V,
        "Repository:spec.moverDefaults.cache.metadataCacheSize",
    ),
    unmodeled(
        "metadata-cache-size-limit-mb",
        V,
        "hard cap above the soft metadata-cache budget; the soft budget is sized to fit \
         the cache volume",
    ),
    unmodeled(
        "metadata-min-sweep-age",
        V,
        "minimum age before a metadata-cache item may be evicted",
    ),
    unmodeled(
        "index-min-sweep-age",
        V,
        "minimum age before an index-cache item may be evicted",
    ),
    unmodeled(
        "max-list-cache-duration",
        V,
        "how long blob listings are cached",
    ),
    owned(
        "check-for-updates",
        B,
        "always off (KOPIA_CHECK_FOR_UPDATES=false): movers make no calls to GitHub",
    ),
    owned(
        "readonly",
        B,
        "set for read-only connections only (restores, browse sessions, replication \
         sources, read-only bootstraps), which must never write to the repository",
    ),
    unmodeled(
        "description",
        V,
        "a human label stored in the mover's throwaway config file",
    ),
    rejected(
        "enable-actions",
        B,
        ACTIONS,
        Some("SnapshotPolicy:spec.hooks"),
    ),
];

pub(in crate::kopia_flags) const REPOSITORY_CREATE: &[FlagSpec] = &[
    modeled("block-hash", V, "Repository:spec.create.hash"),
    modeled("encryption", V, "Repository:spec.create.encryption"),
    modeled("ecc", V, "Repository:spec.create.ecc.algorithm"),
    modeled(
        "ecc-overhead-percent",
        V,
        "Repository:spec.create.ecc.overheadPercent",
    ),
    modeled("object-splitter", V, "Repository:spec.create.splitter"),
    short(
        owned(
            "create-only",
            B,
            "Kopiur creates and then connects in one bootstrap step",
        ),
        'c',
    ),
    unmodeled(
        "format-version",
        V,
        "forces an older repository format; kopia's default is the current stable one",
    ),
    modeled(
        "retention-mode",
        V,
        "Repository:spec.parameters.blobRetention",
    ),
    modeled(
        "retention-period",
        V,
        "Repository:spec.parameters.blobRetention",
    ),
    unmodeled(
        "format-block-key-derivation-algorithm",
        V,
        "key-derivation algorithm for the format blob; kopia's default is fine",
    ),
];

pub(in crate::kopia_flags) const REPOSITORY_SYNC_TO: &[FlagSpec] = &[
    modeled("update", B, "RepositoryReplication:spec.sync.update"),
    modeled("delete", B, "RepositoryReplication:spec.sync.deleteExtra"),
    short(
        owned(
            "dry-run",
            B,
            "a replication run must copy; a dry run would report success with nothing copied",
        ),
        'n',
    ),
    modeled("parallel", V, "RepositoryReplication:spec.sync.parallel"),
    modeled("must-exist", B, "RepositoryReplication:spec.sync.mustExist"),
    modeled("times", B, "RepositoryReplication:spec.sync.times"),
];

pub(in crate::kopia_flags) const REPOSITORY_STATUS: &[FlagSpec] = &[
    short(
        rejected(
            "reconnect-token",
            B,
            "prints a token that reconnects to the repository into the mover's log",
            None,
        ),
        't',
    ),
    short(
        rejected(
            "reconnect-token-with-password",
            B,
            "prints the repository password into the mover's log",
            None,
        ),
        's',
    ),
    owned("json", B, JSON),
];

pub(in crate::kopia_flags) const REPOSITORY_THROTTLE_SET: &[FlagSpec] = &[
    modeled(
        "download-bytes-per-second",
        V,
        "Repository:spec.moverDefaults.throttle.downloadBytesPerSecond",
    ),
    modeled(
        "upload-bytes-per-second",
        V,
        "Repository:spec.moverDefaults.throttle.uploadBytesPerSecond",
    ),
    modeled(
        "read-requests-per-second",
        V,
        "Repository:spec.moverDefaults.throttle.readOpsPerSecond",
    ),
    modeled(
        "write-requests-per-second",
        V,
        "Repository:spec.moverDefaults.throttle.writeOpsPerSecond",
    ),
    unmodeled(
        "list-requests-per-second",
        V,
        "caps blob listings per second; unthrottled by default",
    ),
    unmodeled(
        "concurrent-reads",
        V,
        "caps concurrent blob reads; unthrottled by default",
    ),
    unmodeled(
        "concurrent-writes",
        V,
        "caps concurrent blob writes; unthrottled by default",
    ),
];

pub(in crate::kopia_flags) const REPOSITORY_SET_CLIENT: &[FlagSpec] = &[
    owned(
        "read-only",
        B,
        "Kopiur flips the client read-only bit itself around operations that must not \
         write",
    ),
    owned(
        "read-write",
        B,
        "Kopiur flips the client read-only bit itself around operations that must not \
         write",
    ),
    unmodeled(
        "description",
        V,
        "a human label in the mover's throwaway config file",
    ),
    owned(
        "username",
        V,
        "the kopia identity is resolved from the policy and repository identityDefaults",
    ),
    owned(
        "hostname",
        V,
        "the kopia identity is resolved from the policy and repository identityDefaults",
    ),
    unmodeled(
        "repository-format-cache-duration",
        V,
        "how long the format blob is cached in the mover",
    ),
    unmodeled(
        "disable-repository-format-cache",
        B,
        "disables the format-blob cache in the mover",
    ),
];

pub(in crate::kopia_flags) const REPOSITORY_SET_PARAMETERS: &[FlagSpec] = &[
    unmodeled(
        "max-pack-size-mb",
        V,
        "pack file size; kopia's default suits object storage",
    ),
    unmodeled(
        "index-version",
        V,
        "index format version; kopia's default is the current one",
    ),
    modeled(
        "retention-mode",
        V,
        "Repository:spec.parameters.blobRetention",
    ),
    modeled(
        "retention-period",
        V,
        "Repository:spec.parameters.blobRetention",
    ),
    rejected(
        "upgrade",
        B,
        "an irreversible repository format upgrade that every client must support first; \
         do it deliberately with the kopia CLI, not from a reconcile",
        None,
    ),
    modeled(
        "epoch-refresh-frequency",
        V,
        "Repository:spec.parameters.epoch.refreshFrequency",
    ),
    modeled(
        "epoch-min-duration",
        V,
        "Repository:spec.parameters.epoch.minDuration",
    ),
    unmodeled(
        "epoch-cleanup-safety-margin",
        V,
        "safety margin before old epochs are cleaned up; kopia's default is the safe one",
    ),
    modeled(
        "epoch-advance-on-count",
        V,
        "Repository:spec.parameters.epoch.advanceOnCount",
    ),
    modeled(
        "epoch-advance-on-size-mb",
        V,
        "Repository:spec.parameters.epoch.advanceOnSizeMiB",
    ),
    modeled(
        "epoch-delete-parallelism",
        V,
        "Repository:spec.parameters.epoch.deleteParallelism",
    ),
    modeled(
        "epoch-checkpoint-frequency",
        V,
        "Repository:spec.parameters.epoch.checkpointFrequency",
    ),
];

pub(in crate::kopia_flags) const REPOSITORY_VALIDATE_PROVIDER: &[FlagSpec] = &[
    unmodeled("num-storage-connections", V, "storage stress-test tuning"),
    unmodeled("concurrency-test-duration", V, "storage stress-test tuning"),
    unmodeled("put-blob-workers", V, "storage stress-test tuning"),
    unmodeled("get-blob-workers", V, "storage stress-test tuning"),
    unmodeled("get-metadata-workers", V, "storage stress-test tuning"),
];
