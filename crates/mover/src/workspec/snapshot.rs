//! Snapshot-side operation payloads: create ([`SnapshotOp`], its input and
//! recipe flags), the [`SnapshotAnchor`] that names one kopia snapshot, and
//! the delete / batch-delete / pin operations that act on an anchored snapshot.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::PolicyArgsSpec;

/// How a [`SnapshotOp`]'s bytes are produced. Resolved from
/// [`SnapshotOp::stdin`] by [`snapshot_input`].
///
/// An enum rather than an `Option` check at each use site: the two inputs need
/// completely different execution (walk a mounted path vs. exec a pod and pipe its
/// stdout), and matching exhaustively is what stops a future third input from
/// silently falling into the filesystem path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotInput<'a> {
    /// Snapshot whatever is mounted at `source_path` (the PVC/NFS path).
    Filesystem,
    /// Exec a command in a workload pod and pipe its stdout into kopia; nothing is
    /// mounted and `source_path` is the VIRTUAL root the artifact is recorded under.
    Stream(&'a StreamExecSpec),
}

/// THE resolver for how a backup run gets its bytes.
pub fn snapshot_input(op: &SnapshotOp) -> SnapshotInput<'_> {
    match &op.stdin {
        Some(spec) => SnapshotInput::Stream(spec),
        None => SnapshotInput::Filesystem,
    }
}

/// Exec a command in one running workload pod and pipe ONE of its standard
/// streams, for a backup (the command's stdout IS the data) or a restore (the
/// restored bytes go to the command's stdin).
///
/// ONE type for both directions, deliberately. The producer and consumer forms
/// were byte-identical structs — same fields, same wire names — and two names for
/// one shape is a drift surface: a field added to the producer and forgotten on
/// the consumer compiles clean and silently loses the knob on restores. The ROLE
/// is carried by the enum that borrows this spec, [`SnapshotInput::Stream`] vs
/// [`RestoreOutput::Stream`](super::RestoreOutput::Stream), where a reconcile path must already match
/// exhaustively; it does not need a second struct to restate it.
///
/// The controller resolves the selector into this spec at plan time and the mover
/// re-resolves the pod at exec time — the Job can start minutes after the CR was
/// written, by which point the pod may have been rescheduled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamExecSpec {
    /// Namespace to resolve `pod_selector` in.
    pub namespace: String,
    /// Rendered label-selector query (`k=v,...`) identifying the workload pod.
    pub pod_selector: String,
    /// Container to exec in; absent uses the pod's default container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    /// argv to run. Element 0 is the program; this is not a shell line. As a
    /// producer its stdout is captured; as a consumer it receives the restored
    /// bytes on stdin.
    pub command: Vec<String>,
    /// The single virtual file inside the snapshot: the name the producer's stdout
    /// is stored as, or the entry a consumer reads back.
    pub file_name: String,
    /// Wall-clock bound on the command, in seconds.
    pub timeout_seconds: u64,
}

/// Payload for a backup run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotOp {
    /// Absolute path inside the mover pod to snapshot (e.g. `/data`).
    ///
    /// With `stdin` set this is instead the VIRTUAL root kopia records the streamed
    /// artifact under (e.g. `/stream/postgres.sql`); nothing is read from the pod's
    /// filesystem.
    pub source_path: String,
    /// Present ⇒ this run's bytes come from a command's stdout rather than from a
    /// mounted path. Read it through [`snapshot_input`], which turns it into the
    /// exhaustively-matched [`SnapshotInput`]. `#[serde(default)]` so work-spec JSON
    /// written before this field existed still decodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdin: Option<StreamExecSpec>,
    /// Tags to attach to the snapshot (`key:value` pairs).
    #[serde(default)]
    pub tags: BTreeMap<String, String>,
    /// Resolved kopia `policy set` knobs to apply to this snapshot's source path
    /// before `snapshot create` (compression / never-compress / ignore rules /
    /// ignore-cache-dirs / backup-side error handling / upload parallelism /
    /// extraArgs). The controller resolves these from
    /// `SnapshotPolicy.spec.{compression,files,errorHandling,upload,extraArgs}`
    /// (ADR-0005 §13(b)/§13(f), ADR-0004 §4b). Empty ⇒ the path scope holds no
    /// policy and inherits the identity/global ones.
    #[serde(default, skip_serializing_if = "PolicyArgsSpec::is_empty")]
    pub policy: PolicyArgsSpec,
    /// `snapshot create --[no-]fail-fast` (M4 flag sweep, issue #216 category
    /// sweep). Resolved from `SnapshotPolicy.spec.errorHandling.failFast`.
    /// `#[serde(default)]` so old-wire work-spec JSON (stamped before this
    /// field existed) still decodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fail_fast: Option<bool>,
    /// `snapshot create --upload-limit-mb` (M4 flag sweep). Resolved from
    /// `SnapshotPolicy.spec.upload.limitMb`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_limit_mb: Option<i64>,
    /// `snapshot create --description` (M4 flag sweep). Per-invocation, from
    /// `Snapshot.spec.description` (not the recipe) — scheduled/discovered
    /// runs never set this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `snapshot create --force-hash` (#708). Resolved from
    /// `SnapshotPolicy.spec.upload.forceHashPercent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_hash_percent: Option<u8>,
    /// Extra `snapshot create` flags (#708), from
    /// `SnapshotPolicy.spec.kopiaArgs.snapshotCreate` (admission-checked against
    /// the kopia flag table). Appended after every flag Kopiur sets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub create_extra_args: Vec<String>,
}

impl SnapshotOp {
    /// Translate the carried `snapshot create` flags into the kopia client's
    /// options. Pure so the workspec→kopia-client mapping is unit-testable.
    pub fn create_options(&self) -> kopiur_kopia::SnapshotCreateOptions {
        kopiur_kopia::SnapshotCreateOptions {
            fail_fast: self.fail_fast,
            upload_limit_mb: self.upload_limit_mb,
            description: self.description.clone(),
            force_hash_percent: self.force_hash_percent,
            extra_args: self.create_extra_args.clone(),
        }
    }
}

/// The `snapshot create` argv flags a `SnapshotPolicy` RECIPE sets (as opposed
/// to `policy set` knobs, which ride [`PolicyArgsSpec`], and per-run fields like
/// `Snapshot.spec.description`). The controller copies these onto every
/// [`SnapshotOp`] it builds; one pure mapping so they can never go inert.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecipeCreateFlags {
    /// `spec.errorHandling.failFast` (only ever `Some(true)`: false leaves kopia's default).
    pub fail_fast: Option<bool>,
    /// `spec.upload.limitMb`.
    pub upload_limit_mb: Option<i64>,
    /// `spec.upload.forceHashPercent` (#708).
    pub force_hash_percent: Option<u8>,
    /// `spec.kopiaArgs.snapshotCreate` (#708).
    pub extra_args: Vec<String>,
}

impl RecipeCreateFlags {
    /// Resolve from a `SnapshotPolicy` spec.
    pub fn from_policy(spec: &kopiur_api::SnapshotPolicySpec) -> Self {
        let up = spec.upload.as_ref();
        Self {
            fail_fast: spec
                .error_handling
                .as_ref()
                .and_then(|e| e.fail_fast.then_some(true)),
            upload_limit_mb: up.and_then(|u| u.limit_mb),
            force_hash_percent: up.and_then(|u| u.force_hash_percent),
            extra_args: spec
                .kopia_args
                .as_ref()
                .map(|k| k.snapshot_create.clone())
                .unwrap_or_default(),
        }
    }
}

/// Stable identity anchors for re-resolving a snapshot's CURRENT manifest id.
///
/// kopia's `UpdateSnapshot` (pin/unpin) assigns a NEW manifest id and deletes
/// the old one, so the id recorded at create time goes stale once a snapshot is
/// pinned. A snapshot's source path and start time survive that rewrite, so the
/// mover re-matches on them (see [`crate::resolve::match_current_manifest`]) to
/// re-stamp `status.snapshot.kopiaSnapshotID` after a pin, and to self-heal a
/// stale id at delete/restore time. All fields are optional so older work specs
/// (and Snapshots with no recorded identity/timing) still round-trip and fall
/// back to the previous behavior.
///
/// `source_path` alone is NOT globally unique: the same PVC subpath repeats
/// across namespaces, and — in a shared repository — across clusters, so a
/// path-only match can select (and, in the delete path, DELETE) a different
/// identity's snapshot. `username`/`hostname` close that hole: when both are
/// present the matchers additionally require them to match; when they are
/// absent (anchors captured before this fix) matching falls back to the
/// previous path-only behavior exactly.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotAnchor {
    /// The snapshotted source path — necessary but not sufficient to match
    /// once two sources share a path; see `username`/`hostname`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_path: String,
    /// RFC3339 start time recorded for this snapshot — the disambiguator when
    /// several snapshots share `source_path`. Absent on older work specs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<String>,
    /// The recorded kopia `username`, when known — required (with `hostname`)
    /// to disambiguate a match by identity, not path alone. Absent on anchors
    /// captured before this fix; matchers then fall back to path-only
    /// behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// The recorded kopia `hostname`, when known. See `username`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
}

impl SnapshotAnchor {
    /// Whether this anchor carries nothing usable (so resolution falls back to
    /// the stored id alone).
    pub fn is_empty(&self) -> bool {
        self.source_path.is_empty() && self.start_time.is_none()
    }

    /// The anchor's `start_time` parsed to a UTC instant, if present and valid.
    pub fn start_instant(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.start_time
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&chrono::Utc))
    }

    /// The `(username, hostname)` identity filter for
    /// [`crate::resolve::match_current_manifest`], or `None` when either half
    /// is missing (older anchors) — in which case matching stays path-only.
    pub fn identity_filter(&self) -> Option<(&str, &str)> {
        self.username.as_deref().zip(self.hostname.as_deref())
    }
}

/// Payload for a snapshot-delete run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotDeleteOp {
    /// The snapshot manifest id to delete.
    pub snapshot_id: String,
    /// Stable identity anchors for the snapshot, used to self-heal a stale
    /// `snapshot_id`: kopia rewrites the manifest id on pin, so the finalizer's
    /// recorded id can point at a deleted manifest while the real (pinned)
    /// snapshot lives under a different id. Without this the idempotent
    /// "no snapshots matched" path would silently ORPHAN the live snapshot under
    /// `deletionPolicy: Delete`. Empty ⇒ delete by id only (old behavior).
    #[serde(default, skip_serializing_if = "SnapshotAnchor::is_empty")]
    pub anchor: SnapshotAnchor,
}

/// Payload for a per-repository batch snapshot-delete run (mass-deletion
/// protection): one mover Job deletes MANY manifest ids, instead of one Job
/// per `Snapshot` CR. The controller's per-repository batch dispatcher emits
/// it. The mover plans the whole batch against one `snapshot list` and deletes
/// it with one bulk `kopia snapshot delete` (see
/// [`crate::batch_delete::plan_batch_delete`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotDeleteBatchOp {
    /// Members, each with its own stale-id self-heal anchor.
    pub items: Vec<SnapshotDeleteItem>,
}

/// One member of a [`SnapshotDeleteBatchOp`]: mirrors [`SnapshotDeleteOp`]'s
/// `snapshot_id`/`anchor` shape exactly (same self-heal semantics, applied
/// per-item instead of to a single delete).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotDeleteItem {
    /// The `metadata.uid` of the `Snapshot` CR this member is for, echoed in the
    /// [`BatchDeleteResult`](crate::batch_delete::BatchDeleteResult). Several members can
    /// record one `snapshot_id`, so that does not identify them. Absent from controllers
    /// that do not read the result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    /// The snapshot manifest id to delete.
    pub snapshot_id: String,
    /// Stable identity anchors for the snapshot, used to self-heal a stale
    /// `snapshot_id` — see [`SnapshotDeleteOp::anchor`]. Empty ⇒ delete by id
    /// only.
    #[serde(default, skip_serializing_if = "SnapshotAnchor::is_empty")]
    pub anchor: SnapshotAnchor,
    /// Ids that OTHER `Snapshot`s record for the snapshot `anchor` describes. The
    /// self-heal must not resolve to one of them: it would delete a snapshot that
    /// has an owner, e.g. the new copy of one that was lost (#935). What they
    /// mean depends on which of them the repository still holds, which is why the
    /// mover decides and the controller just names them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owned_elsewhere: Vec<String>,
}

/// Payload for a snapshot-pin reconcile run (ADR-0005 §13(c)).
///
/// The controller decides whether kopia's pin state needs to change (comparing
/// `Snapshot.spec.pin` against the observed pin) and, when it does, dispatches this
/// op; the mover runs `kopia snapshot pin <id> --add/--remove <pin>` so kopia's own
/// maintenance/expire respects the pin on object stores. Idempotent on the kopia
/// side, so a redundant op is harmless.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotPinOp {
    /// The kopia snapshot manifest id to (un)pin.
    pub snapshot_id: String,
    /// `true` → add the pin (exempt from expiry); `false` → remove it.
    pub pin: bool,
    /// Stable identity anchors for the snapshot. kopia's pin/unpin rewrites the
    /// manifest id (`UpdateSnapshot` saves a new manifest, deletes the old), so
    /// after (un)pinning the mover re-lists and re-resolves the CURRENT id via
    /// these anchors and reports it back, keeping
    /// `status.snapshot.kopiaSnapshotID` pointing at the live manifest. Empty ⇒
    /// the id is left as-is (older work specs).
    #[serde(default, skip_serializing_if = "SnapshotAnchor::is_empty")]
    pub anchor: SnapshotAnchor,
}

/// The fixed pin name kopiur applies to a `Snapshot` whose `spec.pin` is set
/// (ADR-0005 §13(c)). A stable name so add/remove target the same pin and so the
/// pin is recognizable in `kopia snapshot list` output.
pub const KOPIUR_PIN_NAME: &str = "kopiur-retain";
