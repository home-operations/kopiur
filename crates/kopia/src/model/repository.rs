//! Repository models: `kopia repository status --json` — client options,
//! storage, content format, epoch parameters and blob retention.

use serde::{Deserialize, Serialize};

/// Client identity options reported by `kopia repository status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientOptions {
    /// The configured hostname for this client.
    #[serde(default)]
    pub hostname: String,
    /// The configured username for this client.
    #[serde(default)]
    pub username: String,
    /// Human-readable repository description.
    #[serde(default)]
    pub description: String,
    /// Whether snapshot actions are enabled.
    #[serde(default)]
    pub enable_actions: bool,
}

/// Storage backend block from `kopia repository status`. `config` is left as a
/// raw JSON value because its shape is backend-specific (filesystem path vs S3
/// bucket/endpoint vs ...).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageInfo {
    /// Backend type, e.g. "filesystem", "s3", "gcs".
    #[serde(default, rename = "type")]
    pub storage_type: String,
    /// Backend-specific configuration, opaque here.
    #[serde(default)]
    pub config: serde_json::Value,
}

/// Content format block from `kopia repository status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentFormat {
    /// Hash algorithm, e.g. "BLAKE2B-256-128".
    #[serde(default)]
    pub hash: String,
    /// Encryption algorithm, e.g. "AES256-GCM-HMAC-SHA256".
    #[serde(default)]
    pub encryption: String,
    /// Repository format version.
    #[serde(default)]
    pub version: u32,
    /// Epoch-manager parameters, when the repository uses the epoch index (format v2+).
    /// Absent on older formats, hence `Option`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch_parameters: Option<EpochParameters>,
}

/// kopia's epoch-manager parameters, as reported inside
/// `repository status --json` → `contentFormat.epochParameters`.
///
/// **This block does not follow the `rename_all = "camelCase"` convention the rest of this
/// module uses** — kopia serializes the Go struct's field names verbatim, so the keys are
/// PascalCase with no consistent rule between them (`MinEpochDuration` vs
/// `EpochRefreshFrequency` vs `FullCheckpointFrequency` vs `DeleteParallelism`). Hence the
/// explicit per-field renames; `crates/kopia/tests/fixtures/repository_status.json` carries
/// real kopia 0.23 output and pins the shape.
///
/// Units are Go-native and not what the flag names suggest:
/// - durations are `time.Duration` **nanoseconds** (as [`MaintenanceCadence::interval`](super::MaintenanceCadence::interval) is);
/// - `EpochAdvanceOnTotalSizeBytesThreshold` is **bytes**, and the `--epoch-advance-on-size-mb`
///   flag that sets it means **MiB** — `7` yields `7340032` (7 × 1048576), even though kopia's
///   own log line renders it as "7.3 MB".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpochParameters {
    /// Whether the epoch manager is enabled on this repository.
    #[serde(rename = "Enabled", default)]
    pub enabled: bool,
    /// Minimum epoch age before it may advance, in nanoseconds (kopia default 24h).
    #[serde(rename = "MinEpochDuration", default)]
    pub min_epoch_duration_ns: i64,
    /// How often clients re-read epoch state, in nanoseconds (kopia default 20m).
    #[serde(rename = "EpochRefreshFrequency", default)]
    pub epoch_refresh_frequency_ns: i64,
    /// Grace window protecting index blobs a concurrent writer may still need, in
    /// nanoseconds (kopia default 4h).
    #[serde(rename = "CleanupSafetyMargin", default)]
    pub cleanup_safety_margin_ns: i64,
    /// Index-blob count that triggers an epoch advance (kopia default 20).
    #[serde(rename = "EpochAdvanceOnCountThreshold", default)]
    pub advance_on_count: i64,
    /// Total index size in **bytes** that triggers an epoch advance (kopia default 10 MiB).
    #[serde(rename = "EpochAdvanceOnTotalSizeBytesThreshold", default)]
    pub advance_on_total_size_bytes: i64,
    /// Epochs between full index checkpoints (kopia default 7).
    #[serde(rename = "FullCheckpointFrequency", default)]
    pub checkpoint_frequency: i64,
    /// Parallelism for epoch-cleanup deletions (kopia default 4).
    #[serde(rename = "DeleteParallelism", default)]
    pub delete_parallelism: i64,
}

/// Result of `kopia repository status --json`.
///
/// The repository's stable identity is `uniqueIDHex` (kopia's JSON key, hence
/// the explicit rename). We keep the high-value fields typed and leave the rest
/// (volume capacity, object format, epoch params) for future expansion without
/// breaking on unknown fields.
///
/// Parse a trimmed status object — note the `uniqueIDHex` key maps to
/// `unique_id_hex`, and unknown fields (here `extraFutureField`) are tolerated:
///
/// ```
/// use kopiur_kopia::RepositoryStatus;
///
/// let json = r#"{
///     "configFile": "/config/repository.config",
///     "uniqueIDHex": "deadbeef",
///     "clientOptions": {"hostname": "prod", "username": "mydb"},
///     "storage": {"type": "s3", "config": {"bucket": "backups"}},
///     "contentFormat": {"hash": "BLAKE2B-256-128", "encryption": "AES256-GCM-HMAC-SHA256", "version": 3},
///     "extraFutureField": 42
/// }"#;
/// let status: RepositoryStatus = serde_json::from_str(json).unwrap();
/// assert_eq!(status.unique_id_hex, "deadbeef");
/// assert_eq!(status.storage.storage_type, "s3");
/// assert_eq!(status.content_format.version, 3);
/// assert_eq!(status.client_options.username, "mydb");
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryStatus {
    /// Path to the local repository config file.
    #[serde(default)]
    pub config_file: String,
    /// The repository's stable unique id. kopia's key is `uniqueIDHex`.
    #[serde(default, rename = "uniqueIDHex")]
    pub unique_id_hex: String,
    /// Client identity options.
    pub client_options: ClientOptions,
    /// Storage backend info.
    pub storage: StorageInfo,
    /// Content format (hash/encryption/version).
    pub content_format: ContentFormat,
    /// Object-lock blob retention, from kopia's `kopia.blobcfg` blob.
    ///
    /// **Top-level**, unlike the epoch parameters nested under `contentFormat` — do not
    /// follow that pattern here. `omitempty` on both inner keys means kopia emits `{}` when
    /// retention is off, so an all-default value is the "disabled" observation, not a
    /// missing one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_retention: Option<BlobRetention>,
}

/// Blob retention as reported by `kopia repository status --json` → `blobRetention`.
///
/// Mirrors kopia's `format.BlobStorageConfiguration`. Unlike the sibling [`EpochParameters`],
/// the keys here **are** camelCase (kopia gives that struct explicit JSON tags), and unlike
/// it this type cannot be `Copy` — it carries a `String`.
///
/// `retentionPeriod` is a Go `time.Duration`, so the unit is **nanoseconds** (the same
/// convention as [`MaintenanceCadence::interval`](super::MaintenanceCadence::interval)), not seconds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobRetention {
    /// `GOVERNANCE`, `COMPLIANCE`, or empty when retention is off.
    #[serde(rename = "retentionMode", default)]
    pub mode: String,
    /// Retention period in **nanoseconds**; `0` when retention is off.
    #[serde(rename = "retentionPeriod", default)]
    pub period_ns: i64,
}

impl BlobRetention {
    /// Whether retention is actually in force. Mirrors kopia's own `IsRetentionEnabled()`:
    /// a non-empty mode AND a non-zero period — kopia treats a half-set config as off.
    pub fn is_enabled(&self) -> bool {
        !self.mode.is_empty() && self.period_ns != 0
    }
}
