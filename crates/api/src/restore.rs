//! The `Restore` CRD — a restore from a snapshot/identity to a PVC, or a passive
//! populator source. ADR-0001 §3.6, ADR-0003 §4.6.

use crate::common::{
    CredentialProjection, FailurePolicy, MoverSpec, ObjectRef, PvcAccessMode, RepositoryRef,
    ResolvedIdentity,
};
use crate::snapshot_policy::StreamExec;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A restore operation from a snapshot/identity into a PVC, or a passive populator source.
#[derive(CustomResource, Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[kube(
    group = "kopiur.home-operations.com",
    version = "v1alpha1",
    kind = "Restore",
    namespaced,
    status = "RestoreStatus",
    shortname = "kopiarestore",
    category = "kopiur",
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"Source","type":"string","jsonPath":".status.sourceKind"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
// §15: operator-authored CEL in the CRD schema — exactly one of
// target.pvc/target.pvcRef/target.populator/target.streamExec. Validates in the
// apiserver + CI (`kubeconform`), complementing the webhook. `target` is required so
// `has(self.target)` is always true; the rule counts the present sub-keys.
//
// MUST list every `RestoreTarget` variant. The Rust enum being exhaustive does NOT
// keep this in step — a variant added there but not here is rejected by the API
// SERVER before the webhook or any reconciler ever sees it, with a message naming
// only the old variants. (That is exactly how `streamExec` first failed on a real
// cluster.) `restore_target_cel_rule_lists_every_variant` is the guard.
#[schemars(extend("x-kubernetes-validations" = [{
    "rule": "[has(self.target.pvc), has(self.target.pvcRef), has(self.target.populator), has(self.target.streamExec)].filter(x, x).size() == 1",
    "message": "exactly one of target.pvc, target.pvcRef, target.populator, target.streamExec"
}]))]
#[serde(rename_all = "camelCase")]
/// Desired state of a Restore: where to read from, where to write to, and how to behave when the snapshot is missing.
pub struct RestoreSpec {
    /// The repository to read from; derived from `source` when omitted, required only with `source.identity`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<RepositoryRef>,
    /// Where to read data from (snapshotRef, fromPolicy, or identity).
    pub source: RestoreSource,
    /// Where to write the restored data (pvc, pvcRef, or populator).
    pub target: RestoreTarget,
    /// kopia restore behavior (file deletion, permission/atomicity handling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<RestoreOptions>,
    /// Restore only some paths out of the snapshot instead of its whole root —
    /// a partial restore (e.g. bring back one deleted file into a live, shared
    /// PVC). Absent restores everything. Not allowed with `target.streamExec`,
    /// which already selects exactly one file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<PathSelection>,
    /// What to do when the referenced snapshot doesn't exist yet, and how long to wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<RestorePolicy>,
    /// Opt-in copying of the repository's credential Secret(s) into the mover's namespace (default off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_projection: Option<CredentialProjection>,
    /// Per-run mover overrides for this restore's Job (resources, cache, `securityContext`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mover: Option<MoverSpec>,
    /// Mover `Job` retry/deadline limits (`backoffLimit`, `activeDeadlineSeconds`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_policy: Option<FailurePolicy>,
}

/// Where to restore from; exactly one variant.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum RestoreSource {
    /// A `Snapshot` CR (scheduled, manual, or discovered).
    SnapshotRef(ObjectRef),
    /// A `SnapshotPolicy` CR, resolved via identity even with no `Snapshot` CR present (deploy-or-restore).
    FromPolicy(FromPolicy),
    /// A raw kopia identity (foreign writers / aged-out catalog); requires `spec.repository`.
    Identity(IdentitySource),
}

impl RestoreSource {
    /// Stable discriminant string for status/metrics.
    ///
    /// ```
    /// use kopiur_api::common::ObjectRef;
    /// use kopiur_api::restore::RestoreSource;
    ///
    /// let src = RestoreSource::SnapshotRef(ObjectRef { name: "pg-20260524".into(), namespace: None });
    /// assert_eq!(src.kind_str(), "SnapshotRef");
    ///
    /// // Externally tagged: each variant deserializes under its own camelCase key.
    /// let from_cfg: RestoreSource =
    ///     serde_json::from_value(serde_json::json!({ "fromPolicy": { "name": "pg" } })).unwrap();
    /// assert_eq!(from_cfg.kind_str(), "FromPolicy");
    /// ```
    pub fn kind_str(&self) -> &'static str {
        match self {
            RestoreSource::SnapshotRef(_) => "SnapshotRef",
            RestoreSource::FromPolicy(_) => "FromPolicy",
            RestoreSource::Identity(_) => "Identity",
        }
    }
}

/// The `fromPolicy` source: resolve a snapshot via a `SnapshotPolicy`'s identity, even when no `Snapshot` CR exists yet.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FromPolicy {
    /// Name of the `SnapshotPolicy` whose identity selects the snapshot.
    pub name: String,
    /// Namespace of the `SnapshotPolicy`; absent = the `Restore`'s own namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Restore the newest snapshot at or before this RFC3339 timestamp (point-in-time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    /// Which snapshot to pick: 0 = latest, 1 = previous, and so on.
    #[serde(default = "default_offset")]
    #[schemars(default = "default_offset")]
    pub offset: i64,
    /// The kopia source path to restore FROM, overriding the path kopiur derives
    /// from the policy.
    ///
    /// Normally the path is derived: a policy with one plain `pvc:`/`nfs` source
    /// contributes its own path, and a `pvcSelector` policy contributes the path
    /// its `sourcePathStrategy` would have produced for the PVC being restored
    /// (`/pvc/<name>` or `/pvc/<namespace>/<name>`) — the same rule the backup
    /// side used when it wrote the snapshot, so a fan-out restore fills each PVC
    /// from ITS OWN snapshot instead of the newest snapshot of any member.
    ///
    /// Set this when the derivation is ambiguous or wrong: selector sources that
    /// disagree on `sourcePathStrategy`/`sourcePathOverride` (kopiur fails closed
    /// rather than guess), a policy whose selector sources share one
    /// `sourcePathOverride`, or a cross-namespace `target.pvcRef` whose derived
    /// `/pvc/<namespace>/<name>` names a namespace the repository never saw.
    ///
    /// Mirrors `IdentitySource::source_path`: it selects which kopia source to
    /// READ, it does not change where the data is written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 4096))]
    pub source_path: Option<String>,
}

/// serde/schemars `default` for [`FromPolicy::offset`] — `0`, the latest snapshot
/// (ADR-0005 §1). A named fn so it backs BOTH `#[serde(default = ...)]` and
/// `#[schemars(default = ...)]`, which is what makes schemars 1 emit the OpenAPI
/// `default:` in the generated CRD schema.
fn default_offset() -> i64 {
    0
}

/// The `identity` source: a raw kopia `username@hostname:path` identity; requires `spec.repository`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IdentitySource {
    /// The kopia `username` to match.
    pub username: String,
    /// The kopia `hostname` to match.
    pub hostname: String,
    /// The kopia source path to match; absent matches any path for the identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    /// Pin an exact kopia snapshot by ID.
    #[serde(
        default,
        rename = "snapshotID",
        skip_serializing_if = "Option::is_none"
    )]
    pub snapshot_id: Option<String>,
    /// Restore the newest snapshot at or before this RFC3339 timestamp (point-in-time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    /// Which snapshot to pick: 0 = latest, 1 = previous, and so on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<i64>,
}

/// Where to restore to; exactly one variant.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum RestoreTarget {
    /// Operator creates the PVC.
    Pvc(PvcTemplate),
    /// Write into an existing PVC.
    PvcRef(ObjectRef),
    /// Passive populator mode: the restore is claimed by a PVC's `spec.dataSourceRef`.
    Populator(PopulatorTarget),
    /// Stream one virtual file out of the snapshot into a command's stdin in a
    /// running Pod — the companion of a `stream` backup source (e.g. feeding a
    /// `pg_dumpall` artifact back through `psql`). Writes no PVC.
    StreamExec(StreamExecTarget),
}

impl RestoreTarget {
    /// Stable discriminant string for status/metrics.
    ///
    /// ```
    /// use kopiur_api::common::ObjectRef;
    /// use kopiur_api::restore::RestoreTarget;
    ///
    /// let into_existing = RestoreTarget::PvcRef(ObjectRef { name: "data".into(), namespace: None });
    /// assert_eq!(into_existing.kind_str(), "PvcRef");
    ///
    /// // Externally tagged: `{ pvc: {...} }` selects the create-PVC variant.
    /// let created: RestoreTarget =
    ///     serde_json::from_value(serde_json::json!({ "pvc": { "name": "restored" } })).unwrap();
    /// assert_eq!(created.kind_str(), "Pvc");
    /// ```
    pub fn kind_str(&self) -> &'static str {
        match self {
            RestoreTarget::Pvc(_) => "Pvc",
            RestoreTarget::PvcRef(_) => "PvcRef",
            RestoreTarget::Populator(_) => "Populator",
            RestoreTarget::StreamExec(_) => "StreamExec",
        }
    }
}

/// Feed one virtual file from the snapshot into a command's stdin, in exactly one
/// running Pod.
///
/// The reverse of a `stream` backup source. Deliberately opt-in and deliberately
/// blunt: it runs whatever you name against whatever the selector matches, so point
/// it at a scratch or otherwise prepared database, never at a live production Pod
/// you are not willing to overwrite.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StreamExecTarget {
    /// Which virtual file inside the snapshot to read back — the `fileName` the
    /// backup's stream source used (e.g. `postgres.sql`).
    #[schemars(length(min = 1, max = 255))]
    pub file_name: String,
    /// Where to send it: the command receives the file's bytes on stdin.
    pub workload_exec: StreamExec,
}

/// Passive-populator target marker; its presence selects populator mode.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PopulatorTarget {}

/// Template for a PVC the operator creates as the restore target.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PvcTemplate {
    /// Name of the PVC to create.
    pub name: String,
    /// StorageClass for the new PVC; absent uses the cluster default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class_name: Option<String>,
    /// Requested size of the new PVC (e.g. `100Gi`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<String>,
    /// Access modes for the new PVC; empty defaults to `[ReadWriteOnce]`. Closed
    /// enum in the schema; a non-canonical value persisted before enforcement
    /// decodes as [`PvcAccessMode::Unknown`] and is rejected per-CR with the
    /// value quoted (webhook + reconciler, via `validate_access_modes`) instead
    /// of poisoning the typed watcher.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub access_modes: Vec<PvcAccessMode>,
}

/// kopia restore behavior knobs (M2 flag sweep). Every `Option` field's `None`
/// reproduces kopia's own default — an all-`None`, `enableFileDeletion: false`
/// instance yields the exact same `restore_args` argv produced before these
/// fields existed. The tri-state booleans map to kopia's `--[no-]flag` grammar
/// (`Some(true)` → `--flag`, `Some(false)` → `--no-flag`, `None` → omit).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreOptions {
    /// Delete files in the target that are not present in the snapshot (exact mirror); off by default.
    /// Wired to kopia's `--[no-]delete-extra` (previously a silent no-op — see issue #216 gap sweep).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enable_file_deletion: bool,
    /// Continue past permission errors during restore (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_permission_errors: Option<bool>,
    /// Write files atomically via a temp file + rename (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_files_atomically: Option<bool>,
    /// `--parallel`: restore parallelism (kopia default `8`; `1` disables parallelism).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel: Option<u32>,
    /// `--[no-]write-sparse-files`: attempt to write files sparsely, allocating the
    /// minimum disk space needed (kopia default `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_sparse_files: Option<bool>,
    /// `--[no-]skip-owners`: skip restoring file owners (kopia default `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_owners: Option<bool>,
    /// `--[no-]skip-permissions`: skip restoring file permissions (kopia default `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_permissions: Option<bool>,
    /// `--[no-]skip-times`: skip restoring file modification times (kopia default `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_times: Option<bool>,
    /// `--[no-]overwrite-files`: overwrite existing files in the target (kopia default `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overwrite_files: Option<bool>,
    /// `--[no-]overwrite-directories`: overwrite existing directories in the target
    /// (kopia default `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overwrite_directories: Option<bool>,
    /// `--[no-]overwrite-symlinks`: overwrite existing symlinks in the target
    /// (kopia default `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overwrite_symlinks: Option<bool>,
    /// `--[no-]ignore-errors`: ignore all restore errors and continue (kopia default `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_errors: Option<bool>,
    /// `--[no-]skip-existing`: skip files/symlinks that already exist in the target
    /// (kopia default `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_existing: Option<bool>,
}

/// Which paths of the snapshot to restore (a partial restore).
///
/// Each path is relative to the snapshot root and is written to the SAME
/// relative location under the target: `docs/report.odt` restores to
/// `<target>/docs/report.odt`, and `music/album` restores that whole directory
/// tree to `<target>/music/album`. Nothing outside the selected paths is
/// read or written — sibling files in the target are left exactly as they are.
///
/// Every path must exist in the snapshot: a path that does not fails the whole
/// `Restore` before ANY data is written, naming the missing path(s).
///
/// Combined with `options.enableFileDeletion: true`, deletion is scoped to each
/// selected DIRECTORY: files under `<target>/<path>` that are absent from the
/// snapshot's `<path>` are deleted; nothing outside a selected path is ever
/// deleted. A selected file is simply overwritten.
///
/// A symbolic link in the live target on the way to a selected path (e.g.
/// `docs -> /elsewhere` when `docs/report.odt` is selected) fails the restore
/// before anything is written, since writing through it could land outside the
/// target volume.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PathSelection {
    /// Snapshot-root-relative paths to restore (files or directories), e.g.
    /// `docs/report.odt` or `music/album`. Relative, `/`-separated, normalized:
    /// no leading `/`, no `.` or `..` segments, no empty segments (`a//b`), no
    /// trailing `/`. At most 64 paths and 16 KiB in total, no duplicates, and no
    /// path inside another selected path (selecting `docs` already restores
    /// `docs/report.odt`).
    #[schemars(length(min = 1, max = 64), inner(length(min = 1, max = 4096)))]
    pub paths: Vec<String>,
}

/// How the restore reacts to a missing snapshot and how long it waits.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestorePolicy {
    /// What to do when the resolved source matches no snapshot (`Fail`/`Continue`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_missing_snapshot: Option<OnMissingSnapshot>,
    /// How long to wait for the source snapshot to appear before giving up (e.g. `5m`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_timeout: Option<String>,
    /// What to do when the mover cannot reach the repository (`Retry`/`Fail`).
    /// Absent means `Retry`: the restore goes back to `Pending` and runs again
    /// once the repository is `Ready`. `Fail` makes such a failure final.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_repository_unavailable: Option<OnRepositoryUnavailable>,
    /// Limits and pacing for `onRepositoryUnavailable: Retry`. Absent means
    /// no attempt cap, no time limit, and a 30s backoff doubling to 10m.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_retry: Option<RepositoryRetry>,
}

/// Default first delay before a restore is retried after a repository outage.
pub const DEFAULT_REPOSITORY_RETRY_INITIAL: std::time::Duration =
    std::time::Duration::from_secs(30);
/// Default ceiling for the delay between repository-outage retries.
pub const DEFAULT_REPOSITORY_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(600);

/// What to do when a restore's mover cannot reach the repository. Defaults to
/// `Retry`, so an outage never leaves a restore-on-create PVC stuck `Pending`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum OnRepositoryUnavailable {
    /// Go back to `Pending` and run again once the repository is `Ready`.
    #[default]
    Retry,
    /// Treat the failure as final.
    Fail,
}

/// Limits and pacing for retrying a restore after a repository outage.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryRetry {
    /// Give up after this many failed attempts. Absent means no cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_attempts: Option<u32>,
    /// Give up once this long has passed since the first failure (e.g. `6h`).
    /// Absent means no time limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<String>,
    /// Delay between attempts. Absent means `30s` doubling up to `10m`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backoff: Option<RetryBackoff>,
}

/// The delay between repository-outage retries: it starts at `initial` and
/// doubles after each failed attempt, up to `max`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetryBackoff {
    /// Delay before the first retry (e.g. `30s`, the default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial: Option<String>,
    /// Longest delay between retries (e.g. `10m`, the default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<String>,
}

/// `policy.onRepositoryUnavailable` + `policy.repositoryRetry` resolved to what
/// a reconciler acts on, with every default applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepositoryOutagePolicy {
    /// Retry after a repository outage, within these limits.
    Retry(ResolvedRepositoryRetry),
    /// A repository outage fails the restore for good.
    Fail,
}

/// [`RepositoryRetry`] with its defaults applied and its durations parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedRepositoryRetry {
    /// Attempt cap; `None` means no cap.
    pub max_attempts: Option<u32>,
    /// Time limit measured from the first failure; `None` means no limit.
    pub within: Option<std::time::Duration>,
    /// Delay before the first retry.
    pub initial: std::time::Duration,
    /// Longest delay between retries (never below `initial`).
    pub max: std::time::Duration,
}

impl Default for ResolvedRepositoryRetry {
    fn default() -> Self {
        Self {
            max_attempts: None,
            within: None,
            initial: DEFAULT_REPOSITORY_RETRY_INITIAL,
            max: DEFAULT_REPOSITORY_RETRY_MAX,
        }
    }
}

impl RestorePolicy {
    /// Resolve the repository-outage policy. Unparseable or zero durations fall
    /// back to the defaults; the webhook rejects them at admission, so this is
    /// only a defensive path for an object admitted without the webhook.
    pub fn repository_outage(&self) -> RepositoryOutagePolicy {
        match self.on_repository_unavailable.unwrap_or_default() {
            OnRepositoryUnavailable::Fail => RepositoryOutagePolicy::Fail,
            OnRepositoryUnavailable::Retry => {
                let positive = |s: Option<&str>| {
                    s.and_then(crate::duration::parse_go_duration)
                        .filter(|d| !d.is_zero())
                };
                let retry = self.repository_retry.as_ref();
                let backoff = retry.and_then(|r| r.backoff.as_ref());
                let initial = positive(backoff.and_then(|b| b.initial.as_deref()))
                    .unwrap_or(DEFAULT_REPOSITORY_RETRY_INITIAL);
                let max = positive(backoff.and_then(|b| b.max.as_deref()))
                    .unwrap_or(DEFAULT_REPOSITORY_RETRY_MAX)
                    .max(initial);
                RepositoryOutagePolicy::Retry(ResolvedRepositoryRetry {
                    max_attempts: retry.and_then(|r| r.max_attempts).filter(|n| *n > 0),
                    within: positive(retry.and_then(|r| r.within.as_deref())),
                    initial,
                    max,
                })
            }
        }
    }
}

/// The repository-outage policy of a spec whose `policy` may be absent.
pub fn repository_outage_policy(policy: Option<&RestorePolicy>) -> RepositoryOutagePolicy {
    match policy {
        Some(p) => p.repository_outage(),
        None => RepositoryOutagePolicy::Retry(ResolvedRepositoryRetry::default()),
    }
}

/// What to do when the resolved source matches no snapshot. Defaults to `Fail`
/// (fail-closed) so an explicit restore can never silently no-op; choose
/// `Continue` to provision an empty volume instead (deploy-or-restore).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum OnMissingSnapshot {
    /// Fail-closed; the default for explicit `snapshotRef`/`identity` sources.
    #[default]
    Fail,
    /// Proceed with an empty volume (deploy-or-restore); the default for `fromPolicy`.
    Continue,
}

/// Lifecycle phase of a restore.
///
/// ```
/// use kopiur_api::RestorePhase;
///
/// assert_eq!(serde_json::to_value(RestorePhase::Restoring).unwrap(), "Restoring");
/// // An unrecognized phase from a newer operator decodes instead of erroring.
/// let p: RestorePhase = serde_json::from_value(serde_json::json!("Staging")).unwrap();
/// assert_eq!(p, RestorePhase::Unknown("Staging".into()));
/// assert_eq!(serde_json::to_value(&p).unwrap(), "Staging");
/// assert!(!p.is_terminal());
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum RestorePhase {
    /// Admitted but not yet acted on; the default initial phase.
    #[default]
    Pending,
    /// Resolving the source to a concrete snapshot and pinning it to status.
    Resolving,
    /// The mover `Job` is actively writing data into the target.
    Restoring,
    /// The restore finished successfully.
    Completed,
    /// The restore terminally failed; see `conditions` for the reason.
    Failed,
    /// A phase string this build does not recognize (newer operator, or legacy
    /// stored data). Decode-compat only — hidden from the CRD schema, never
    /// produced by this build, never terminal.
    Unknown(String),
}

crate::common::phase_serde!(RestorePhase, "Lifecycle phase of a restore.");

impl RestorePhase {
    /// Whether this phase is **terminal**: the restore reached an end state and
    /// the operator will do no further work on it of its own accord.
    ///
    /// `Pending`, `Resolving`, and `Restoring` are all in-flight — including a
    /// `Pending` restore parked on a structural gate (see
    /// [`crate::gates::STRUCTURAL_GATES`]), which never progresses but is
    /// emphatically not finished. A `Restore` has no deletion phase of its own,
    /// so unlike `SnapshotPhase` there is no wedged-finalizer case to exclude.
    ///
    /// Pure + exhaustive so the single definition lives in one tested place.
    ///
    /// ```
    /// use kopiur_api::RestorePhase;
    ///
    /// assert!(RestorePhase::Completed.is_terminal());
    /// assert!(RestorePhase::Failed.is_terminal());
    /// assert!(!RestorePhase::Pending.is_terminal());
    /// assert!(!RestorePhase::Resolving.is_terminal());
    /// assert!(!RestorePhase::Restoring.is_terminal());
    /// assert!(!RestorePhase::Unknown("Staging".into()).is_terminal());
    /// ```
    pub fn is_terminal(&self) -> bool {
        match self {
            Self::Completed | Self::Failed => true,
            Self::Pending | Self::Resolving | Self::Restoring => false,
            // Conservative surface-it policy: a phase this build cannot
            // interpret is never reported as finished, so a newer operator's
            // in-flight restore stays visible to an older CLI/reconciler.
            Self::Unknown(_) => false,
        }
    }

    /// Whether this phase is the **decode sentinel** — a value the running build
    /// cannot interpret, kept verbatim by [`Unknown`](Self::Unknown) instead of
    /// failing the whole typed `list()`/watch (#359, defect 3).
    ///
    /// Same narrow contract as [`SnapshotPhase::is_unknown`](crate::SnapshotPhase::is_unknown):
    /// `true` means only "this string is not a phase this binary knows". A
    /// canonical variant added later is not the sentinel, which is why the
    /// `match` is written out exhaustively rather than left as a `matches!`.
    ///
    /// ```
    /// use kopiur_api::RestorePhase;
    ///
    /// assert!(RestorePhase::Unknown("Staging".into()).is_unknown());
    /// assert!(!RestorePhase::Completed.is_unknown());
    /// assert!(!RestorePhase::Failed.is_unknown());
    /// ```
    pub fn is_unknown(&self) -> bool {
        match self {
            Self::Unknown(_) => true,
            Self::Pending | Self::Resolving | Self::Restoring | Self::Completed | Self::Failed => {
                false
            }
        }
    }
}

impl crate::common::PhaseLabel for RestorePhase {
    const ALL: &'static [Self] = &[
        Self::Pending,
        Self::Resolving,
        Self::Restoring,
        Self::Completed,
        Self::Failed,
    ];
    fn label(&self) -> &str {
        match self {
            Self::Pending => "Pending",
            Self::Resolving => "Resolving",
            Self::Restoring => "Restoring",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::Unknown(s) => s,
        }
    }
    fn unknown(raw: String) -> Self {
        Self::Unknown(raw)
    }
}

/// Observed state of a Restore, written by the controller/mover.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreStatus {
    /// Current lifecycle phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<RestorePhase>,
    /// The pinned source kind (`SnapshotRef`/`FromPolicy`/`Identity`); backs the `SOURCE` printer column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<String>,
    /// `metadata.generation` last reconciled, so stale status is detectable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// The source resolved and pinned at admission; never re-resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<ResolvedRestore>,
    /// Resolved target details (the PVC written to / populator handshake).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<RestoreTargetStatus>,
    /// Start/end timestamps for the restore run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<RestoreTiming>,
    /// When the `policy.waitTimeout` window OPENED (RFC3339) — the first reconcile on which
    /// the restore could actually proceed (its repository reached `Ready`, and for a
    /// `target.populator` a PVC already claims it), NOT when the Restore was created. The
    /// window does NOT open while the referenced `Repository` object or `fromPolicy`
    /// `SnapshotPolicy` doesn't exist: the restore parks in `Pending`
    /// (`ReferentAvailable=False`, reason `RestoreReferentMissing`) and stays unstamped. It
    /// DOES still open for a `snapshotRef` whose `Snapshot` row doesn't exist yet (so
    /// `onMissingSnapshot` can fire for a ref that never appears) and for a restore whose
    /// mover Job already launched. Stamped once and then honored verbatim, so the window
    /// survives controller restarts and Job pod retries; cleared when a populator re-opens
    /// resolution for a re-created claim, so that claim gets the full window again. Absent
    /// means the window has not opened yet (or no `policy.waitTimeout` is configured, in
    /// which case there is no window to anchor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_started_at: Option<String>,
    /// When the `policy.waitTimeout` window was PAUSED (RFC3339) because the
    /// repository was suspended (`spec.suspend: true`) or not `Ready` (its
    /// backend unreachable) while this restore — or one of its populator
    /// claims — was still waiting to launch. Set on the first such pass that
    /// finds an open window; on the first pass after the repository is
    /// available again, every still-waiting anchor
    /// (`waitStartedAt`, and each unlaunched claim's `waitStartedAt`) is moved
    /// forward by the paused interval and this field is cleared, so time spent
    /// suspended or in an outage never consumes the window. Absent when nothing
    /// is paused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_paused_at: Option<String>,
    /// Bytes/files restored so far, patched periodically by the mover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<RestoreProgress>,
    /// Standard Kubernetes conditions carrying the human-readable status/reason.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
    /// The last lines of the run's output, written by the mover at the terminal transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_tail: Option<String>,
    /// Structured terminal-failure detail (kopia error class, stderr tail, retry hint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<crate::common::FailureBlock>,
    /// Retry bookkeeping for a direct restore whose mover could not reach the
    /// repository (`policy.onRepositoryUnavailable: Retry`). Absent for a
    /// populator restore, which tracks it per claim under `claims.<pvc>.retry`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<RestoreRetryStatus>,
    /// Cleanup bookkeeping: when the projected credential copy was last
    /// reclaimed. Cleared each time a new mover Job is launched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<crate::snapshot::CleanupStatus>,
    /// Per-claimant state for a `target.populator` restore, keyed by the claiming
    /// PVC's name (#443).
    ///
    /// A populator `Restore` is claimed by EVERY PVC whose `spec.dataSourceRef`
    /// names it, not just the first, and each claimant gets its own prime PVC, its
    /// own mover `Job` and its own kopia source path — so each needs its own state.
    /// A **map**, not a list, because an RFC-7386 merge patch merges map keys but
    /// REPLACES arrays: N concurrent populate movers each patch only their own key
    /// and can never clobber a sibling (the same reason as
    /// `SnapshotPolicyStatus.verificationStamps`).
    ///
    /// Absent for a direct `target.pvc`/`target.pvcRef` restore, which keeps using
    /// the top-level `resolved`/`target`/`waitStartedAt`/`logTail`/`failure`.
    ///
    /// The schema renders as an object with `additionalProperties`, which PRUNES
    /// unknown keys — so every field any writer (controller or mover) puts under
    /// `claims.<pvc>` must exist on `RestoreClaimStatus`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub claims: std::collections::BTreeMap<String, RestoreClaimStatus>,
    /// Where this populator restore's prime PVCs and mover Jobs live when that
    /// is not the `Restore`'s own namespace: set under the repository's
    /// `execution.mode: Central`, absent otherwise. Pinned before anything is
    /// created there, so cleanup finds the objects even after the repository's
    /// `execution` is edited or the repository is deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<RestoreExecutionStatus>,
}

/// The pinned location of a centrally executed populator restore.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreExecutionStatus {
    /// The namespace holding the prime PVCs and mover Jobs (the operator
    /// namespace).
    pub namespace: String,
}

/// The state of ONE claiming PVC of a `target.populator` restore (#443).
///
/// Written by the controller (every field except `resolved`/`observedAt`/
/// `logTail`/`failure`) and by that claim's mover `Job`, which nests its status
/// patch under `status.claims.<pvc>` and deliberately omits `phase` — the
/// controller owns claim phase exactly as it owns the top-level one.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreClaimStatus {
    /// `metadata.uid` of the claiming PVC this record describes. A record whose
    /// uid no longer matches the live claimant is STALE — the PVC was deleted and
    /// re-created — so the claim re-arms and the old claim's prime PVC / Job / PV
    /// are reaped under the recorded uid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    /// Lifecycle phase of this claim; absent means "not observed yet".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<RestoreClaimPhase>,
    /// Machine-readable reason for the current phase (`PopulatingPrimePvc`,
    /// `MoverJobFailed`, `SourcePathAmbiguous`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Human-readable what / why / fix for the current phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The kopia source path this claim restores FROM, derived from the policy's
    /// `sourcePathStrategy` (or pinned from `source.fromPolicy.sourcePath`).
    /// Recorded so a fan-out restore is auditable: each claim shows which member's
    /// data it read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    /// The source this claim resolved and pinned; never re-resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<ResolvedRestore>,
    /// The prime PVC provisioned for this claim's populate handshake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc_prime: Option<String>,
    /// The mover `Job` populating this claim's prime PVC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    /// When THIS claim's `policy.waitTimeout` window opened (RFC3339) — the first
    /// pass on which this claim could actually proceed. Per-claim because
    /// claimants appear at different times: a sibling created an hour later gets
    /// its own full window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_started_at: Option<String>,
    /// When this claim's mover last patched (RFC3339). Mover-owned: every
    /// `StatusUpdate` carries it, and the field must exist here or the schema's
    /// `additionalProperties` pruning would silently drop the mover's whole patch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    /// The last lines of this claim's mover output, written once at its terminal
    /// transition. Mover-owned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_tail: Option<String>,
    /// Structured terminal-failure detail for this claim. Mover-owned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<crate::common::FailureBlock>,
    /// Retry bookkeeping for this claim after a repository outage.
    /// Controller-owned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<RestoreRetryStatus>,
}

/// Retry bookkeeping for a restore (or one populator claim) whose mover could
/// not reach the repository. Controller-owned.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreRetryStatus {
    /// Failed attempts counted so far.
    #[serde(default)]
    pub attempts: u32,
    /// When the first counted attempt failed (RFC3339); `repositoryRetry.within`
    /// is measured from here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_failed_at: Option<String>,
    /// The earliest time the next attempt may start (RFC3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_at: Option<String>,
    /// `metadata.uid` of the mover Job whose failure `attempts` already
    /// includes, so the same failed Job is never counted twice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counted_job_uid: Option<String>,
    /// Why the last attempt failed. Kept here because the failed Job and the
    /// mover's own failure detail are removed before the next attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<RetryFailure>,
}

/// Why a retried restore attempt failed.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetryFailure {
    /// The kopia error class (e.g. `RepositoryUnavailable`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub class: String,
    /// The mover operation that failed (e.g. `repository connect`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    /// A one-line description of the failure.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
}

/// Lifecycle phase of ONE claiming PVC of a populator `Restore` (#443).
///
/// Deliberately a separate closed enum from [`RestorePhase`]: a claim has states
/// the Restore does not (`Rebinding`, `AlreadyBound`), and the Restore-level
/// phase is the AGGREGATE over these. Named `*Phase` on purpose, so
/// `cargo xtask check-phases` polices every branch on it.
///
/// ```
/// use kopiur_api::RestoreClaimPhase;
///
/// assert_eq!(serde_json::to_value(RestoreClaimPhase::Populating).unwrap(), "Populating");
/// // An unrecognized phase from a newer operator decodes instead of erroring.
/// let p: RestoreClaimPhase = serde_json::from_value(serde_json::json!("Staging")).unwrap();
/// assert_eq!(p, RestoreClaimPhase::Unknown("Staging".into()));
/// assert_eq!(serde_json::to_value(&p).unwrap(), "Staging");
/// assert!(!p.is_terminal());
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum RestoreClaimPhase {
    /// Observed, but nothing has run for it yet — waiting on a scheduling hint
    /// (`WaitForFirstConsumer`), on the repository, or on the source snapshot.
    #[default]
    Pending,
    /// A mover `Job` is writing this claim's prime PVC.
    Populating,
    /// The prime volume is written and its `PersistentVolume` was rebound to the
    /// claim; waiting for the PV controller to complete the bind.
    Rebinding,
    /// The claim is bound to the volume this restore populated. Terminal.
    Populated,
    /// The claim was ALREADY bound when first observed, so there was nothing to
    /// populate — a CSI volume-populator only fills an UNBOUND claim. A truthful
    /// terminal no-op (#233): no prime PVC, no mover run.
    AlreadyBound,
    /// This claim terminally failed; `reason`/`message` say why. Terminal for the
    /// CLAIM only — siblings keep going, and re-creating this claiming PVC
    /// re-arms it.
    Failed,
    /// A phase string this build does not recognize (newer operator, or legacy
    /// stored data). Decode-compat only — hidden from the CRD schema, never
    /// produced by this build, never terminal.
    Unknown(String),
}

crate::common::phase_serde!(
    RestoreClaimPhase,
    "Lifecycle phase of one claiming PVC of a populator restore."
);

impl RestoreClaimPhase {
    /// Whether this claim reached an end state and the operator will do no
    /// further work on it of its own accord.
    ///
    /// `Failed` IS terminal here, and that is what lets the fan-out stop
    /// short-circuiting the WHOLE `Restore` on `Failed`: the failure is scoped to
    /// this claim, its siblings keep going, and what re-arms it is deleting and
    /// re-creating the claiming PVC (which mints a new uid, hence a new record) —
    /// never a re-drive of the old one.
    ///
    /// Pure + exhaustive, so the single definition lives in one tested place.
    ///
    /// ```
    /// use kopiur_api::RestoreClaimPhase;
    ///
    /// assert!(RestoreClaimPhase::Populated.is_terminal());
    /// assert!(RestoreClaimPhase::AlreadyBound.is_terminal());
    /// assert!(RestoreClaimPhase::Failed.is_terminal());
    /// assert!(!RestoreClaimPhase::Pending.is_terminal());
    /// assert!(!RestoreClaimPhase::Populating.is_terminal());
    /// assert!(!RestoreClaimPhase::Rebinding.is_terminal());
    /// assert!(!RestoreClaimPhase::Unknown("Staging".into()).is_terminal());
    /// ```
    pub fn is_terminal(&self) -> bool {
        match self {
            Self::Populated | Self::AlreadyBound | Self::Failed => true,
            Self::Pending | Self::Populating | Self::Rebinding => false,
            // Conservative surface-it policy, same as `RestorePhase::is_terminal`:
            // a phase this build cannot interpret is never reported as finished.
            Self::Unknown(_) => false,
        }
    }

    /// Whether this phase is the **decode sentinel** — a value the running build
    /// cannot interpret, kept verbatim by [`Unknown`](Self::Unknown) instead of
    /// failing the whole typed `list()`/watch for the Kind.
    ///
    /// ```
    /// use kopiur_api::RestoreClaimPhase;
    ///
    /// assert!(RestoreClaimPhase::Unknown("Staging".into()).is_unknown());
    /// assert!(!RestoreClaimPhase::Populated.is_unknown());
    /// ```
    pub fn is_unknown(&self) -> bool {
        match self {
            Self::Unknown(_) => true,
            Self::Pending
            | Self::Populating
            | Self::Rebinding
            | Self::Populated
            | Self::AlreadyBound
            | Self::Failed => false,
        }
    }
}

impl crate::common::PhaseLabel for RestoreClaimPhase {
    const ALL: &'static [Self] = &[
        Self::Pending,
        Self::Populating,
        Self::Rebinding,
        Self::Populated,
        Self::AlreadyBound,
        Self::Failed,
    ];
    fn label(&self) -> &str {
        match self {
            Self::Pending => "Pending",
            Self::Populating => "Populating",
            Self::Rebinding => "Rebinding",
            Self::Populated => "Populated",
            Self::AlreadyBound => "AlreadyBound",
            Self::Failed => "Failed",
            Self::Unknown(s) => s,
        }
    }
    fn unknown(raw: String) -> Self {
        Self::Unknown(raw)
    }
}

/// Which outcome the source resolution pinned, once and never re-resolved.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
pub enum ResolutionOutcome {
    /// The source resolved to a concrete kopia snapshot (see `kopiaSnapshotID`).
    Snapshot,
    /// The source matched no snapshot; `Continue` chose an empty (deploy-or-restore) volume.
    NoSnapshot,
}

/// The source resolved and pinned at admission, so a restore never silently retargets.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRestore {
    /// Which outcome the resolution pinned (`Snapshot`/`NoSnapshot`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<ResolutionOutcome>,
    /// The exact kopia snapshot manifest id the source resolved to; pinned once.
    #[serde(
        default,
        rename = "kopiaSnapshotID",
        skip_serializing_if = "Option::is_none"
    )]
    pub kopia_snapshot_id: Option<String>,
    /// The concrete `Snapshot` CR the source resolved to, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_ref: Option<ObjectRef>,
    /// The repository the snapshot lives in, resolved from the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<RepositoryRef>,
    /// Timestamp at which the source was pinned (RFC3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_at: Option<String>,
    /// The resolved kopia identity (`username@hostname:path`) of the snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<ResolvedIdentity>,
}

/// Resolved restore target details written to status.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreTargetStatus {
    /// Populator handshake (passive / pvc-create modes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc_prime: Option<String>,
    /// The PVC actually written to (created or pre-existing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc_ref: Option<ObjectRef>,
}

/// Start/end timestamps of a restore run.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreTiming {
    /// When the mover began restoring (RFC3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<String>,
    /// When the restore reached a terminal phase (RFC3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_time: Option<String>,
}

/// Live progress counters patched by the mover during a restore.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RestoreProgress {
    /// Total bytes restored so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_restored: Option<i64>,
    /// Total files restored so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_restored: Option<i64>,
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cel_guard_tests;
