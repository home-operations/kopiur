//! Snapshot models: the `userName@host:path` source, `snapshot create` results
//! (and the deduped-run outcome), `snapshot list` entries, and the manifest
//! `tag:` prefix helper.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Strip kopia's `tag:` manifest-key prefix from a snapshot `tags` map, yielding the
/// tags under the keys the CLI was given (`--tags key:value` → manifest `tag:key`).
///
/// kopia splits each `--tags` argument on the FIRST colon and stores the key with a
/// `tag:` prefix in the manifest (verified against the pinned 0.23.1 binary by
/// `integration_roundtrip::tag_mechanics_...`). Keys without the prefix are kept
/// verbatim, so a kopia release that dropped the prefix would degrade gracefully
/// instead of hiding every tag.
///
/// ```
/// use std::collections::BTreeMap;
/// let mut m = BTreeMap::new();
/// m.insert("tag:kopiur-meta".to_string(), "{\"schema\":1}".to_string());
/// m.insert("bare".to_string(), "kept".to_string());
/// let u = kopiur_kopia::user_tags(&m);
/// assert_eq!(u.get("kopiur-meta").map(String::as_str), Some("{\"schema\":1}"));
/// assert_eq!(u.get("bare").map(String::as_str), Some("kept"));
/// ```
pub fn user_tags(tags: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    tags.iter()
        .map(|(k, v)| (k.strip_prefix("tag:").unwrap_or(k).to_string(), v.clone()))
        .collect()
}

/// Kopia's snapshot identity triple: `userName@host:path`. Present on both
/// snapshot-create results and snapshot-list entries.
///
/// kopia's JSON spells the user component `userName`; the typed field is
/// `user_name`:
///
/// ```
/// use kopiur_kopia::SnapshotSource;
///
/// let src: SnapshotSource =
///     serde_json::from_str(r#"{"host":"prod","userName":"mydb","path":"/data"}"#).unwrap();
/// assert_eq!(src.user_name, "mydb");
/// assert_eq!(src.identity(), "mydb@prod:/data");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotSource {
    /// The kopia "host" component of identity.
    pub host: String,
    /// The kopia "user" component of identity. kopia's JSON key is `userName`.
    pub user_name: String,
    /// The absolute source path that was snapshotted.
    pub path: String,
}

impl SnapshotSource {
    /// Render kopia's canonical `user@host:path` identity string.
    pub fn identity(&self) -> String {
        format!("{}@{}:{}", self.user_name, self.host, self.path)
    }
}

/// Directory summary embedded under a root entry (`summ`). Carries the
/// aggregate counts kopia computed while walking the tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirSummary {
    /// Total logical size in bytes.
    #[serde(default)]
    pub size: u64,
    /// Number of files.
    #[serde(default)]
    pub files: u64,
    /// Number of symlinks.
    #[serde(default)]
    pub symlinks: u64,
    /// Number of directories.
    #[serde(default)]
    pub dirs: u64,
    /// Newest mtime found in the tree.
    #[serde(default, rename = "maxTime")]
    pub max_time: Option<DateTime<Utc>>,
    /// Count of entries that failed during the walk **as fatal errors**. NOTE: this is
    /// `0` when the failures were *ignored* by an `ignore-file-errors`/`ignore-dir-errors`
    /// policy — in that case the snapshot still completes (exit 0) but the entries are in
    /// [`DirSummary::errors`], which is the reliable "what got skipped" signal.
    #[serde(default, rename = "numFailed")]
    pub num_failed: u64,
    /// Per-entry errors kopia hit while walking the tree (e.g. `permission denied`).
    /// Populated whether the errors were fatal (exit 1) OR ignored by policy (exit 0), so
    /// this is how an otherwise-silent *incomplete* snapshot is detected.
    #[serde(default)]
    pub errors: Vec<EntryError>,
    /// kopia's `IncompleteReason` mirrored into the root summary (`checkpoint`,
    /// `canceled`, …). See [`SnapshotListEntry::incomplete_reason`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete: Option<String>,
}

/// One `{path, error}` entry from a snapshot's `rootEntry.summ.errors`. Kopia records the
/// source-relative path and the full error string for every entry it could not include.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryError {
    /// Source-relative path of the entry that failed (e.g. `secret_dir`).
    #[serde(default)]
    pub path: String,
    /// The full error string (e.g. `... permission denied`).
    #[serde(default)]
    pub error: String,
}

/// The `rootEntry` of a snapshot — the top directory object plus its summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RootEntry {
    /// Entry name (basename of the snapshotted path).
    #[serde(default)]
    pub name: String,
    /// Entry type, e.g. "d" for directory.
    #[serde(default, rename = "type")]
    pub entry_type: String,
    /// The kopia object id of the root (the `k...` handle).
    #[serde(default)]
    pub obj: String,
    /// Aggregate directory summary. Optional because non-directory roots omit
    /// it.
    #[serde(default, rename = "summ")]
    pub summary: Option<DirSummary>,
}

/// Result of `kopia snapshot create <path> --json`.
///
/// kopia emits a single JSON object on stdout. The aggregate counts live under
/// `rootEntry.summ`; the create result itself does not carry a top-level
/// `stats` block (that appears on snapshot-list entries). We surface
/// convenience accessors for the common stats the mover reports.
///
/// Parse a representative kopia create result and read the convenience
/// accessors that pull from `rootEntry.summ`:
///
/// ```
/// use kopiur_kopia::SnapshotCreateResult;
///
/// let json = r#"{
///     "id": "k9c0ffee",
///     "source": {"host": "prod", "userName": "mydb", "path": "/data"},
///     "startTime": "2026-06-02T03:13:59Z",
///     "endTime": "2026-06-02T03:14:00Z",
///     "rootEntry": {
///         "name": "data", "type": "d", "obj": "k1",
///         "summ": {"size": 4096, "files": 12, "dirs": 3, "numFailed": 1}
///     }
/// }"#;
/// let r: SnapshotCreateResult = serde_json::from_str(json).unwrap();
/// assert_eq!(r.id, "k9c0ffee");
/// assert_eq!(r.source.identity(), "mydb@prod:/data");
/// assert_eq!(r.total_bytes(), 4096);
/// assert_eq!(r.file_count(), 12);
/// assert_eq!(r.error_count(), 1);
/// ```
///
/// The accessors return `0` when the root summary is absent rather than
/// panicking:
///
/// ```
/// use kopiur_kopia::SnapshotCreateResult;
///
/// let json = r#"{
///     "id": "k1",
///     "source": {"host": "h", "userName": "u", "path": "/p"},
///     "startTime": "2026-06-02T03:13:59Z",
///     "endTime": "2026-06-02T03:14:00Z"
/// }"#;
/// let r: SnapshotCreateResult = serde_json::from_str(json).unwrap();
/// assert_eq!(r.total_bytes(), 0);
/// assert_eq!(r.file_count(), 0);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotCreateResult {
    /// The new snapshot's manifest id.
    pub id: String,
    /// Identity of the snapshot.
    pub source: SnapshotSource,
    /// Free-form description (usually empty).
    #[serde(default)]
    pub description: String,
    /// When the snapshot started.
    pub start_time: DateTime<Utc>,
    /// When the snapshot finished.
    pub end_time: DateTime<Utc>,
    /// Root directory entry with its summary.
    #[serde(default)]
    pub root_entry: Option<RootEntry>,
    /// Snapshot tags as stored on the manifest — keys carry kopia's `tag:` prefix
    /// (strip with [`user_tags`]). Empty for untagged snapshots and on kopia
    /// versions that omit the field; an empty map is elided on re-serialization
    /// (these types also ride the mover result wire).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
}

/// What a `kopia snapshot create` actually did.
///
/// Two outcomes, both successes, and they are NOT interchangeable:
///
/// * [`Created`](Self::Created) — a new manifest exists and this run owns it.
/// * [`Unchanged`](Self::Unchanged) — kopia declined to write one because the
///   source is byte-identical to the previous snapshot (its retention knob
///   `ignoreIdenticalSnapshots`). There is **no new manifest**, and crucially
///   nothing this run may claim: the newest manifest for this identity belongs
///   to the *previous* `Snapshot` CR, which owns it via a finalizer and will
///   delete it when retention prunes that CR.
///
/// Modelled as an enum rather than `Option<SnapshotCreateResult>` so the
/// distinction cannot be `unwrap_or_default`-ed away. Collapsing it is exactly
/// the bug: a deduped run recorded as an ordinary success goes looking for
/// "its" snapshot, finds its predecessor's, and two CRs end up claiming one
/// manifest (#351).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotCreateOutcome {
    /// kopia wrote a new manifest; this run owns it.
    ///
    /// Boxed so the enum stays small: `SnapshotCreateResult` is ~320 bytes and
    /// `Unchanged` is zero-sized, and every caller moves the result out
    /// immediately.
    Created(Box<SnapshotCreateResult>),
    /// kopia deduped: nothing changed, so no manifest was written and this run
    /// owns nothing. The previous snapshot remains the live restore point.
    Unchanged,
}

impl SnapshotCreateResult {
    /// Total logical bytes in the snapshot, from the root summary (0 if absent).
    pub fn total_bytes(&self) -> u64 {
        self.root_entry
            .as_ref()
            .and_then(|r| r.summary.as_ref())
            .map(|s| s.size)
            .unwrap_or(0)
    }

    /// Total file count in the snapshot, from the root summary (0 if absent).
    pub fn file_count(&self) -> u64 {
        self.root_entry
            .as_ref()
            .and_then(|r| r.summary.as_ref())
            .map(|s| s.files)
            .unwrap_or(0)
    }

    /// Number of entries that failed during the walk (0 if absent).
    pub fn error_count(&self) -> u64 {
        self.root_entry
            .as_ref()
            .and_then(|r| r.summary.as_ref())
            .map(|s| s.num_failed)
            .unwrap_or(0)
    }

    /// The per-entry errors kopia recorded (empty if none / absent). Non-empty even when
    /// the errors were *ignored* by policy (exit 0) — the canonical signal that a snapshot
    /// is **incomplete** (some source entries were skipped).
    pub fn entry_errors(&self) -> &[EntryError] {
        self.root_entry
            .as_ref()
            .and_then(|r| r.summary.as_ref())
            .map(|s| s.errors.as_slice())
            .unwrap_or(&[])
    }
}

/// The `stats` block present on each `kopia snapshot list --json` entry. These
/// are the new/modified/unchanged-style counters.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotStats {
    /// Total logical size of all included files.
    #[serde(default)]
    pub total_size: u64,
    /// Size excluded by policy.
    #[serde(default)]
    pub excluded_total_size: u64,
    /// Number of files kopia READ (hashed) during this snapshot — NOT the number
    /// of files in it. kopia increments this only for files it uploads in full;
    /// a file served from cache bumps [`Self::cached_files`] instead, so a
    /// snapshot of an unchanged source reports `0` here (#646). For "how many
    /// files does this snapshot hold" use [`SnapshotListEntry::files_in_snapshot`].
    #[serde(default)]
    pub file_count: u64,
    /// Files served from cache (unchanged since the prior snapshot).
    #[serde(default)]
    pub cached_files: u64,
    /// Files re-read because they were new or modified.
    #[serde(default)]
    pub non_cached_files: u64,
    /// Number of directories.
    #[serde(default)]
    pub dir_count: u64,
    /// Files excluded by policy.
    #[serde(default)]
    pub excluded_file_count: u64,
    /// Directories excluded by policy.
    #[serde(default)]
    pub excluded_dir_count: u64,
    /// Errors that were ignored (per ignore-error policy).
    #[serde(default)]
    pub ignored_error_count: u64,
    /// Hard errors encountered.
    #[serde(default)]
    pub error_count: u64,
}

/// One entry from `kopia snapshot list --json`.
///
/// Unlike the create result, list entries carry a top-level `stats` block and a
/// `retentionReason` array (the kopia GFS classes keeping the snapshot alive):
///
/// ```
/// use kopiur_kopia::SnapshotListEntry;
///
/// let json = r#"{
///     "id": "k1",
///     "source": {"host": "prod", "userName": "mydb", "path": "/data"},
///     "startTime": "2026-06-02T03:13:59Z",
///     "endTime": "2026-06-02T03:14:00Z",
///     "stats": {"totalSize": 4096, "fileCount": 12, "errorCount": 0},
///     "retentionReason": ["latest-1", "daily-1"]
/// }"#;
/// let entry: SnapshotListEntry = serde_json::from_str(json).unwrap();
/// assert_eq!(entry.id, "k1");
/// assert_eq!(entry.stats.total_size, 4096);
/// assert_eq!(entry.stats.file_count, 12);
/// assert_eq!(entry.retention_reason, vec!["latest-1", "daily-1"]);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotListEntry {
    /// The snapshot manifest id.
    pub id: String,
    /// Identity of the snapshot.
    pub source: SnapshotSource,
    /// Free-form description.
    #[serde(default)]
    pub description: String,
    /// When the snapshot started.
    pub start_time: DateTime<Utc>,
    /// When the snapshot finished.
    pub end_time: DateTime<Utc>,
    /// Per-snapshot statistics.
    #[serde(default)]
    pub stats: SnapshotStats,
    /// Root directory entry.
    #[serde(default)]
    pub root_entry: Option<RootEntry>,
    /// Why this snapshot is being retained (kopia GFS reasons such as
    /// `latest-1`, `daily-1`). Empty for snapshots outside any retention class.
    #[serde(default)]
    pub retention_reason: Vec<String>,
    /// Snapshot tags as stored on the manifest — keys carry kopia's `tag:` prefix
    /// (strip with [`user_tags`]). Empty for untagged snapshots and on kopia
    /// versions that omit the field; an empty map is elided on re-serialization
    /// (these types also ride the mover result wire).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
    /// kopia's `IncompleteReason`: set (`checkpoint`, `canceled`, …) on a
    /// manifest an interrupted `snapshot create` left behind. kopia's JSON
    /// listing emits these even WITHOUT `--incomplete` (that flag only filters
    /// the text output) — read it through [`Self::incomplete_reason`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete: Option<String>,
}

impl SnapshotListEntry {
    /// How many files this snapshot HOLDS, whether kopia read them this run or
    /// served them from its cache.
    ///
    /// Prefers `rootEntry.summ.files` — the directory tree's own count, and the
    /// same source [`SnapshotCreateResult::file_count`] reads — falling back to
    /// `stats.fileCount + stats.cachedFiles` (saturating) when the root summary
    /// is absent. Never read `stats.file_count` alone as the total: it counts
    /// only files kopia hashed, so it is `0` for a snapshot of an unchanged
    /// source (#646).
    ///
    /// ```
    /// use kopiur_kopia::SnapshotListEntry;
    ///
    /// // A snapshot of an unchanged source: every file came from cache.
    /// let json = r#"{
    ///     "id": "k1",
    ///     "source": {"host": "h", "userName": "u", "path": "/data"},
    ///     "startTime": "2026-06-02T03:13:59Z",
    ///     "endTime": "2026-06-02T03:14:00Z",
    ///     "stats": {"totalSize": 6, "fileCount": 0, "cachedFiles": 2}
    /// }"#;
    /// let entry: SnapshotListEntry = serde_json::from_str(json).unwrap();
    /// assert_eq!(entry.stats.file_count, 0);
    /// assert_eq!(entry.files_in_snapshot(), 2);
    /// ```
    pub fn files_in_snapshot(&self) -> u64 {
        self.root_entry
            .as_ref()
            .and_then(|r| r.summary.as_ref())
            .map(|s| s.files)
            .unwrap_or_else(|| {
                self.stats
                    .file_count
                    .saturating_add(self.stats.cached_files)
            })
    }

    /// How many files and directories kopia could not include, whether that was
    /// fatal or ignored by policy. kopia spreads this over several counters, and
    /// caps the list in `summ.errors`, so this is the largest of them.
    pub fn unreadable_entries(&self) -> u64 {
        let summary = self.root_entry.as_ref().and_then(|r| r.summary.as_ref());
        let listed = summary.map_or(0, |s| s.num_failed.max(s.errors.len() as u64));
        self.stats
            .error_count
            .saturating_add(self.stats.ignored_error_count)
            .max(listed)
    }

    /// Why this manifest is NOT a complete snapshot, or `None` for a complete
    /// one. Reads the top-level marker, falling back to `rootEntry.summ`
    /// (kopia writes both); an empty string is kopia's `omitempty` "complete".
    /// Deliberately an open string, not an enum: ANY reason means incomplete,
    /// so a reason kopia adds later can never be mistaken for complete.
    pub fn incomplete_reason(&self) -> Option<&str> {
        let summ = self
            .root_entry
            .as_ref()
            .and_then(|r| r.summary.as_ref())
            .and_then(|s| s.incomplete.as_deref());
        [self.incomplete.as_deref(), summ]
            .into_iter()
            .flatten()
            .find(|r| !r.is_empty())
    }
}

/// Split a raw `snapshot list --json` result into `(complete, incomplete)`,
/// preserving order. See [`SnapshotListEntry::incomplete_reason`].
pub fn partition_incomplete(
    entries: Vec<SnapshotListEntry>,
) -> (Vec<SnapshotListEntry>, Vec<SnapshotListEntry>) {
    entries
        .into_iter()
        .partition(|e| e.incomplete_reason().is_none())
}
