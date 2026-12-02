//! `spec.parameters` — the mutable kopia repository parameters (blob retention,
//! epoch tuning) and their observed counterparts in status.

#[cfg(doc)]
use super::StorageStats;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Mutable kopia repository parameters (`kopia repository set-parameters`), shared by
/// `Repository` and `ClusterRepository`.
///
/// Deliberately NOT part of `spec.create` ([`crate::common::CreateBehavior`]): that block's
/// whole contract is create-time-fixed-and-immutable, enforced by CEL and the webhook, and
/// these are mutable on a live repository — re-applying them to an existing repo is the
/// entire point.
///
/// Every field is optional with no kopiur-side default: **absent means "don't touch it"**,
/// so declaring nothing here changes nothing about how a repository behaves. Note the
/// consequence for GitOps — *removing* a value you previously set does not restore kopia's
/// default, it leaves the repository at whatever you last applied. Set it back explicitly.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryParameters {
    /// Epoch-manager tuning — how fast kopia closes epochs and therefore how fast index
    /// blobs get compacted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<EpochParameters>,
    /// Object-lock blob retention (S3/Azure/GCS) — ransomware protection. Absent means
    /// "don't touch it"; use `disabled: true` to actively turn it off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_retention: Option<BlobRetention>,
}

/// Object-lock blob retention (`kopia repository set-parameters --retention-mode/--retention-period`).
///
/// Externally tagged, so exactly one variant exists by construction. That is load-bearing
/// rather than stylistic: kopia rejects a mode without a period and a period without a mode
/// ("both retention mode and period must be provided when setting blob retention
/// properties"), and pairing the period *with* the mode in the type makes that error
/// unrepresentable instead of merely validated.
///
/// Requires a backend that supports object lock — S3, Azure, or GCS — **and** a bucket with
/// object lock enabled at creation time (it cannot be turned on afterwards). kopia's flags do
/// not create it. On an unsupported backend `set-parameters` hard-fails with
/// `blob-retention: unsupported put-blob option`, so admission rejects those backends.
///
/// # What this does and does not protect
///
/// The lock is applied when a blob is **written**. Kopiur does not enable kopia's
/// `maintenance set --extend-object-locks`, so locks on blobs that are still needed are never
/// extended: a blob written today under `period: 720h` becomes deletable again in 30 days.
/// Treat it as a rolling floor, not cumulative immutability, and size the period to exceed
/// your longest recovery window. Blobs written *before* retention was enabled — including the
/// repository format blob — are never retroactively locked.
///
/// ```
/// use kopiur_api::repository::{BlobRetention, RetentionWindow};
///
/// // Externally tagged: the wire form is `{ "governance": { "period": "720h" } }`.
/// let r: BlobRetention = serde_json::from_value(serde_json::json!({
///     "governance": { "period": "720h" }
/// }))
/// .unwrap();
/// assert_eq!(r, BlobRetention::Governance(RetentionWindow { period: "720h".into() }));
/// assert_eq!(r.kind_str(), "Governance");
///
/// // Disabling carries no period — kopia ignores it, and the type says so.
/// let off: BlobRetention = serde_json::from_value(serde_json::json!({ "disabled": true }))
///     .unwrap();
/// assert_eq!(off.kind_str(), "Disabled");
/// ```
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum BlobRetention {
    /// `GOVERNANCE` — locked against ordinary deletes, but a sufficiently privileged
    /// identity can still shorten or remove the lock. The safe default for most clusters.
    Governance(RetentionWindow),
    /// `COMPLIANCE` — **nobody can shorten or remove the lock before it expires**, including
    /// the account root. An oversized period is an unfixable storage-cost commitment; there
    /// is no recovery path short of deleting the bucket after expiry.
    Compliance(RetentionWindow),
    /// Actively disable retention (`--retention-mode=none`). Must be `true`.
    ///
    /// A `bool` rather than a unit variant because an externally-tagged unit variant
    /// serializes as the bare string `"Disabled"`, mixing string and object forms in one
    /// `oneOf` and breaking the structural schema. Same shape, and same reason, as
    /// [`AllowedNamespaces::All`](crate::cluster_repository::AllowedNamespaces::All).
    ///
    /// This is distinct from omitting `blobRetention` entirely: absent means "leave the
    /// repository alone", so deleting the block from a manifest can never silently strip
    /// ransomware protection someone configured deliberately.
    Disabled(bool),
}

impl BlobRetention {
    /// Stable discriminant string for status/metrics/printcolumns.
    pub fn kind_str(&self) -> &'static str {
        match self {
            BlobRetention::Governance(_) => "Governance",
            BlobRetention::Compliance(_) => "Compliance",
            BlobRetention::Disabled(_) => "Disabled",
        }
    }

    /// The declared retention window, or `None` when retention is being disabled.
    pub fn window(&self) -> Option<&RetentionWindow> {
        match self {
            BlobRetention::Governance(w) | BlobRetention::Compliance(w) => Some(w),
            BlobRetention::Disabled(_) => None,
        }
    }
}

/// How long a blob stays locked once written.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetentionWindow {
    /// Go-style duration; kopia's minimum is `24h` and there is no maximum.
    ///
    /// Accepts `h`/`m`/`s` (or a bare number of seconds) — **not `d`**. Note that kopia's own
    /// CLI *does* take `30d`, so a period copied from kopia's documentation is rejected here;
    /// write 30 days as `720h`. Kopiur deliberately keeps one duration grammar across every
    /// CRD field rather than matching kopia's per-flag variations.
    pub period: String,
}

/// kopia epoch-manager parameters. Absent fields are left at whatever the repository
/// already has (kopia's defaults, noted per field).
///
/// An epoch may only advance once it is **older than `minDuration`** AND has accumulated
/// `advanceOnCount` blobs or `advanceOnSizeMB` of index data. `minDuration` is a floor, so
/// kopia's 24h default means a busy fleet — say 17 hourly policies at ~60 index blobs/hour
/// — is forced to ~1700 blobs before an epoch may close, and kopia only compacts two epochs
/// behind. The repository then permanently carries thousands of uncompacted index blobs,
/// tripping `IndexBlobHealth` and slowing every mover's connect. Lowering `minDuration` is
/// the lever for that (#258).
///
/// `cleanupSafetyMargin` is deliberately **observable but not settable**: its job is to stop
/// kopia deleting index blobs a concurrent writer still needs, and there is no safe generic
/// advice for lowering it.
///
/// **Every field here has an admission floor** (#458), because `kopia repository
/// set-parameters` merges the flags it is given into the repository's existing parameters and
/// then validates the whole resulting set — so ONE out-of-range value refuses the entire
/// call and discards every other parameter in the same apply. The floors:
///
/// - `minDuration`: at least `10m`, and at least 3x `refreshFrequency` (kopia's untouched
///   `20m` default when none is declared — which is why `minDuration: 10m` alone is
///   rejected, and `60m` is the smallest value that stands on its own).
/// - `refreshFrequency`: at most `80m`, because kopia needs `cleanupSafetyMargin` to be at
///   least 3x it and the margin is stuck at kopia's `4h` default (kopiur cannot set it).
/// - `advanceOnCount`: at least `10`. `advanceOnSizeMiB`: at least `1`.
/// - `checkpointFrequency`: at least `1`. `deleteParallelism`: at least `1`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EpochParameters {
    /// Minimum epoch age before it may advance (kopia default `24h`). A Go-style duration
    /// (`6h`, `90m`). The advance **gate** — no blob count closes an epoch younger than this.
    ///
    /// Must be at least `10m` (kopia's absolute floor) AND at least 3x `refreshFrequency`.
    /// When `refreshFrequency` is not declared, that second bound is measured against
    /// kopia's untouched `20m` default, so `10m` on its own is rejected: use `60m`, or
    /// declare a `refreshFrequency` of a third of it or less alongside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_duration: Option<String>,
    /// How often clients re-read epoch state (kopia default `20m`). Go-style duration.
    ///
    /// At most `80m`: kopia requires `cleanupSafetyMargin >= 3x` this value, and
    /// `cleanupSafetyMargin` is observable-but-not-settable here, so it stays at kopia's
    /// `4h` default and `4h / 3` is a hard ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_frequency: Option<String>,
    /// Index blobs in an epoch that trigger an advance, once older than `minDuration`
    /// (kopia default `20`).
    ///
    /// At least `10` — kopia refuses anything lower with "epoch advance on count too low".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advance_on_count: Option<i64>,
    /// Total index size in an epoch that triggers an advance, once older than `minDuration`
    /// (kopia default `10` MiB).
    ///
    /// At least `1` — kopia refuses anything lower with "epoch advance on size too low",
    /// and 1 MiB is the smallest threshold the flag can express.
    ///
    /// Named `MiB`, not `MB`, with an explicit rename rather than the derived camelCase
    /// (`advanceOnSizeMb`, which reads as *megabit*). The unit is genuinely mebibytes —
    /// kopia's `--epoch-advance-on-size-mb` multiplies by 1048576, so `10` is 10485760
    /// bytes — even though kopia's own log renders the result as "MB". That ambiguity is
    /// this field's main hazard; the API surface should not reproduce it.
    #[serde(
        default,
        rename = "advanceOnSizeMiB",
        skip_serializing_if = "Option::is_none"
    )]
    pub advance_on_size_mb: Option<i64>,
    /// Epochs between full index checkpoints (kopia default `7`).
    ///
    /// At least `1` — kopia refuses anything lower with "invalid epoch range compaction
    /// period".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_frequency: Option<i64>,
    /// Parallelism for epoch cleanup deletions (kopia default `4`).
    ///
    /// At least `1`. This floor is kopiur's own: kopia does not validate the field, so a
    /// non-positive value would ask it to run epoch cleanup with no workers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_parallelism: Option<i64>,
}

/// The epoch parameters the repository ACTUALLY reports, mirrored into `status` from
/// `kopia repository status` at the last bootstrap.
///
/// A separate type from [`EpochParameters`] rather than a reuse, for three reasons: the CRD
/// spec type cannot hold kopia's full output (it omits `enabled` and `cleanupSafetyMargin`);
/// `Option` would mean opposite things in the two positions (spec `None` = "don't touch",
/// status `None` = "kopia didn't report it"); and non-`Option` fields encode "observed means
/// complete" in the type. Same reasoning as [`StorageStats`] being its own type.
///
/// This is what makes the apply honest: it is best-effort, so a failed apply stays visible
/// here as drift from `spec` instead of silently doing nothing.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ObservedEpochParameters {
    /// Whether kopia's epoch manager is enabled on this repository at all.
    pub enabled: bool,
    /// Observed minimum epoch age, as a Go-style duration.
    pub min_duration: String,
    /// Observed epoch-state refresh frequency, as a Go-style duration.
    pub refresh_frequency: String,
    /// Observed cleanup safety margin, as a Go-style duration. Reported for diagnosis;
    /// not settable through `spec.parameters`.
    pub cleanup_safety_margin: String,
    /// Observed index-blob count that triggers an epoch advance.
    pub advance_on_count: i64,
    /// Observed total index size (MiB) that triggers an epoch advance, **rounded up**.
    ///
    /// kopia reports this threshold in BYTES and it need not be a whole number of MiB, so
    /// the mirror rounds up to keep a sub-MiB remainder visible rather than reporting a
    /// value the repository does not actually hold. Drift against `spec` is computed on the
    /// exact byte count, never on this rounded mirror.
    #[serde(rename = "advanceOnSizeMiB")]
    pub advance_on_size_mb: i64,
    /// Observed epochs between full index checkpoints.
    pub checkpoint_frequency: i64,
    /// Observed epoch-cleanup delete parallelism.
    pub delete_parallelism: i64,
}

/// Observed kopia repository parameters, mirrored into `status`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ObservedRepositoryParameters {
    /// The epoch parameters the repository reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<ObservedEpochParameters>,
    /// The blob retention the repository reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_retention: Option<ObservedBlobRetention>,
}

/// The blob retention the repository ACTUALLY reports, mirrored into `status` from
/// `kopia repository status` at the last bootstrap.
///
/// A separate type from [`BlobRetention`] for the same reasons [`ObservedEpochParameters`] is
/// separate from [`EpochParameters`]: the spec type is a closed union that cannot express
/// "kopia reported nothing", and non-`Option` fields encode "observed means complete".
///
/// `mode` is a plain `String`, not the spec enum, because kopia reports an empty mode when
/// retention is off — a value the union deliberately cannot hold. Reporting kopia's own word
/// verbatim also keeps the mirror honest if kopia ever adds a mode kopiur doesn't model.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ObservedBlobRetention {
    /// Whether the repository currently has blob retention in force (kopia's
    /// `IsRetentionEnabled()`: a non-empty mode AND a non-zero period).
    pub enabled: bool,
    /// Observed retention mode exactly as kopia reports it (`GOVERNANCE`, `COMPLIANCE`, or
    /// empty when off).
    pub mode: String,
    /// Observed retention period, as a Go-style duration (`720h`). Empty-equivalent (`0s`)
    /// when retention is off.
    pub period: String,
}
