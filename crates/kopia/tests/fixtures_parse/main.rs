//! Unit tests parsing the captured kopia 0.23 fixture JSON into the typed
//! models. These assert the key fields the operator depends on, and prove the
//! `camelCase` / explicit-rename mapping matches kopia's actual keys.

use kopiur_kopia::{
    MaintenanceInfo, MaintenanceRun, MaintenanceRunExtra, RepositoryStatus, SnapshotCreateResult,
    SnapshotListEntry, reclaimed_bytes_since,
};

mod maintenance_info;
mod repository_status;
mod snapshot_parsing;

const SNAPSHOT_CREATE: &str = include_str!("../fixtures/snapshot_create.json");
const SNAPSHOT_LIST: &str = include_str!("../fixtures/snapshot_list.json");
/// `kopia snapshot list --json` captured from a REAL kopia 0.23.1 filesystem
/// repository holding one complete snapshot and one INCOMPLETE manifest (a
/// `snapshot create` interrupted with SIGINT, which kopia records with
/// `"incomplete":"canceled"` both top-level and under `rootEntry.summ`). It
/// proves JSON mode emits incomplete manifests WITHOUT `--incomplete` — the
/// text-mode-only filter that issue #477 was bitten by.
const SNAPSHOT_LIST_INCOMPLETE: &str = include_str!("../fixtures/snapshot_list_incomplete.json");
/// `kopia snapshot list --json --all` captured from a REAL kopia 0.23.1
/// filesystem repository after snapshotting the SAME unchanged two-file
/// directory twice. The second manifest is served entirely from kopia's
/// cache: `fileCount: 0, cachedFiles: 2` — kopia's `fileCount` counts only
/// files it READ, not files IN the snapshot (issue #646). `rootEntry.summ.files`
/// is the true total in both.
const SNAPSHOT_LIST_CACHE_HIT: &str = include_str!("../fixtures/snapshot_list_cache_hit.json");
const REPOSITORY_STATUS: &str = include_str!("../fixtures/repository_status.json");
const MAINTENANCE_INFO: &str = include_str!("../fixtures/maintenance_info.json");
/// `kopia maintenance info --json` captured from a REAL kopia 0.23.1 filesystem
/// repository immediately BEFORE a `maintenance run --full --safety=none`, and
/// the matching capture immediately after. The run deleted one snapshot's worth
/// of packs, so `full-delete-blobs` reports genuinely-freed bytes in the second.
/// Hand-writing these would defeat their purpose: every key asserted below is a
/// claim about kopia's output, not about ours.
const MAINTENANCE_INFO_BEFORE_FULL: &str =
    include_str!("../fixtures/maintenance_info_before_full.json");
const MAINTENANCE_INFO_AFTER_FULL: &str =
    include_str!("../fixtures/maintenance_info_after_full.json");

/// The bytes kopia actually freed in the captured full run: `full-delete-blobs`
/// deleted 6 packs totalling this much (`deleteUnreferencedPacksStats
/// .deletedTotalSize`). Note it is NOT `snapshotGCStats.deletedContentSize`
/// (6_000_529 in the same capture) — see [`reclaimed_bytes_since`].
const CAPTURED_FULL_RECLAIMED: i64 = 14_022_073;
