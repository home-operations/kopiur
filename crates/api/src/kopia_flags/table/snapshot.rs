//! Flag tables for `kopia snapshot …` commands.

use super::*;

pub(in crate::kopia_flags) const SNAPSHOT_CREATE: &[FlagSpec] = &[
    owned(
        "all",
        B,
        "Kopiur snapshots exactly one source per run; `--all` would snapshot every \
         source this identity ever backed up",
    ),
    modeled("upload-limit-mb", V, "SnapshotPolicy:spec.upload.limitMb"),
    modeled("description", V, "Snapshot:spec.description"),
    modeled("fail-fast", B, "SnapshotPolicy:spec.errorHandling.failFast"),
    modeled(
        "force-hash",
        V,
        "SnapshotPolicy:spec.upload.forceHashPercent",
    ),
    rejected(
        "parallel",
        V,
        "overrides the policy's file-read parallelism for one run, so the policy no \
         longer describes what ran",
        Some("SnapshotPolicy:spec.upload.maxParallelFileReads"),
    ),
    rejected(
        "start-time",
        V,
        "falsifies the snapshot's recorded time, which GFS retention buckets and \
         point-in-time restores are computed from",
        None,
    ),
    rejected(
        "end-time",
        V,
        "falsifies the snapshot's recorded time, which GFS retention buckets and \
         point-in-time restores are computed from",
        None,
    ),
    owned(
        "stdin-file",
        V,
        "set for stream sources from spec.sources[].stream; on a path source it would \
         snapshot the mover's empty stdin instead of the volume",
    ),
    modeled("tags", V, "Snapshot:spec.tags"),
    rejected(
        "pin",
        V,
        "a pin set behind Kopiur's back is invisible to the Snapshot CR that owns the \
         snapshot",
        Some("Snapshot:spec.pin"),
    ),
    owned(
        "override-source",
        V,
        "Kopiur sets the recorded source from the resolved identity; overriding it \
         re-identifies the snapshot and breaks retention, restore and adoption",
    ),
    unmodeled(
        "send-snapshot-report",
        B,
        "sends a report through notification profiles configured in the repository; \
         nothing Kopiur relies on",
    ),
    unmodeled("log-dir-detail", V, LOG_DETAIL),
    unmodeled("log-entry-detail", V, LOG_DETAIL),
    owned("json", B, JSON),
];

pub(in crate::kopia_flags) const SNAPSHOT_RESTORE: &[FlagSpec] = &[
    modeled(
        "overwrite-directories",
        B,
        "Restore:spec.options.overwriteDirectories",
    ),
    modeled("overwrite-files", B, "Restore:spec.options.overwriteFiles"),
    modeled(
        "overwrite-symlinks",
        B,
        "Restore:spec.options.overwriteSymlinks",
    ),
    modeled(
        "write-sparse-files",
        B,
        "Restore:spec.options.writeSparseFiles",
    ),
    unmodeled(
        "consistent-attributes",
        B,
        "only matters when a path source matches several snapshots; Kopiur restores one \
         snapshot by id",
    ),
    unmodeled(
        "mode",
        V,
        "restore output mode override; kopia picks local-filesystem output for a \
         directory target, which is the only target Kopiur uses",
    ),
    modeled("parallel", V, "Restore:spec.options.parallel"),
    modeled("skip-owners", B, "Restore:spec.options.skipOwners"),
    modeled(
        "skip-permissions",
        B,
        "Restore:spec.options.skipPermissions",
    ),
    modeled("skip-times", B, "Restore:spec.options.skipTimes"),
    modeled(
        "ignore-permission-errors",
        B,
        "Restore:spec.options.ignorePermissionErrors",
    ),
    modeled(
        "write-files-atomically",
        B,
        "Restore:spec.options.writeFilesAtomically",
    ),
    modeled("ignore-errors", B, "Restore:spec.options.ignoreErrors"),
    modeled("skip-existing", B, "Restore:spec.options.skipExisting"),
    modeled("delete-extra", B, "Restore:spec.options.enableFileDeletion"),
    rejected(
        "shallow",
        V,
        "writes placeholder files instead of data; the restored volume would not hold \
         the backup",
        None,
    ),
    rejected(
        "shallow-minsize",
        V,
        "only meaningful with `--shallow`, which writes placeholders instead of data",
        None,
    ),
    owned(
        "snapshot-time",
        V,
        "Kopiur resolves the snapshot (by id, offset or asOf) before restoring and \
         passes its id",
    ),
    unmodeled(
        "flush-files",
        B,
        "fsyncs restored files; the Job exits and the volume is unmounted cleanly anyway",
    ),
];

pub(in crate::kopia_flags) const SNAPSHOT_VERIFY: &[FlagSpec] = &[
    modeled(
        "max-errors",
        V,
        "SnapshotPolicy:spec.verification.quick.maxErrors",
    ),
    unmodeled(
        "directory-id",
        V,
        "verifies raw object ids; Kopiur verifies by source",
    ),
    unmodeled(
        "file-id",
        V,
        "verifies raw object ids; Kopiur verifies by source",
    ),
    owned(
        "sources",
        V,
        "Kopiur passes the policy's resolved identities so a verify covers exactly its \
         own snapshots",
    ),
    modeled(
        "parallel",
        V,
        "SnapshotPolicy:spec.verification.quick.parallel",
    ),
    modeled(
        "file-queue-length",
        V,
        "SnapshotPolicy:spec.verification.quick.fileQueueLength",
    ),
    modeled(
        "file-parallelism",
        V,
        "SnapshotPolicy:spec.verification.quick.fileParallelism",
    ),
    modeled(
        "verify-files-percent",
        V,
        "SnapshotPolicy:spec.verification.verifyFilesPercent",
    ),
    unmodeled(
        "json",
        B,
        "Kopiur reads the verify's exit code and log lines, not a JSON report",
    ),
];

pub(in crate::kopia_flags) const SNAPSHOT_LIST: &[FlagSpec] = &[
    short(
        owned(
            "incomplete",
            B,
            "set only by the catalog scan that looks for interrupted snapshots",
        ),
        'i',
    ),
    unmodeled("human-readable", B, "display formatting; Kopiur reads JSON"),
    short(
        unmodeled("delta", B, "display formatting; Kopiur reads JSON"),
        'd',
    ),
    short(
        unmodeled("manifest-id", B, "display formatting; Kopiur reads JSON"),
        'm',
    ),
    unmodeled("retention", B, "display formatting; Kopiur reads JSON"),
    unmodeled("mtime", B, "display formatting; Kopiur reads JSON"),
    unmodeled("owner", B, "display formatting; Kopiur reads JSON"),
    short(
        unmodeled("show-identical", B, "display formatting; Kopiur reads JSON"),
        'l',
    ),
    unmodeled(
        "storage-stats",
        B,
        "extra per-snapshot storage statistics; expensive and unused",
    ),
    unmodeled("reverse", B, "display order; Kopiur sorts itself"),
    short(
        owned(
            "all",
            B,
            "the catalog scan lists every identity in the repository",
        ),
        'a',
    ),
    short(
        unmodeled(
            "max-results",
            V,
            "truncates the listing; Kopiur needs every snapshot to reconcile the catalog",
        ),
        'n',
    ),
    unmodeled("tags", V, "listing filter; Kopiur filters in code"),
    owned("json", B, JSON),
];

pub(in crate::kopia_flags) const SNAPSHOT_DELETE: &[FlagSpec] = &[
    rejected(
        "all-snapshots-for-source",
        B,
        "deletes every snapshot of a source at once; Kopiur deletes exactly the snapshots \
         whose Snapshot CRs are being deleted",
        None,
    ),
    owned(
        "delete",
        B,
        "the confirmation kopia requires; Kopiur passes it only for snapshots it was \
         asked to delete",
    ),
];

pub(in crate::kopia_flags) const SNAPSHOT_PIN: &[FlagSpec] = &[
    modeled("add", V, "Snapshot:spec.pin"),
    modeled("remove", V, "Snapshot:spec.pin"),
];

pub(in crate::kopia_flags) const SNAPSHOT_EXPIRE: &[FlagSpec] = &[
    owned("all", B, "Kopiur expires across every source in one pass"),
    owned(
        "delete",
        B,
        "the confirmation kopia requires; Kopiur decides when an expire really deletes",
    ),
];

pub(in crate::kopia_flags) const SNAPSHOT_ESTIMATE: &[FlagSpec] = &[
    unmodeled("show-files", B, "display only"),
    short(unmodeled("quiet", B, "display only"), 'q'),
    unmodeled(
        "upload-speed",
        V,
        "only changes the estimate's printed time",
    ),
    unmodeled("max-examples-per-bucket", V, "display only"),
];

pub(in crate::kopia_flags) const SNAPSHOT_MIGRATE: &[FlagSpec] = &[
    owned(
        "source-config",
        V,
        "Kopiur connects the source repository itself and passes that config",
    ),
    modeled(
        "sources",
        V,
        "SnapshotReplication:spec.selection.identities",
    ),
    owned(
        "all",
        B,
        "set when the replication selects every identity (no `selection.identities`)",
    ),
    owned(
        "policies",
        B,
        "always off: Kopiur copies policies itself before the migrate \
         (`spec.migrate.policies`), so that no copied retention takes effect",
    ),
    owned(
        "overwrite-policies",
        B,
        "only applies to kopia's own policy copy, which Kopiur does not use; see \
         `spec.migrate.policies: copyOverwrite`",
    ),
    modeled(
        "latest-only",
        B,
        "SnapshotReplication:spec.selection.latestOnly",
    ),
    modeled("parallel", V, "SnapshotReplication:spec.migrate.parallel"),
    unmodeled(
        "apply-ignore-rules",
        B,
        "re-filters migrated snapshots through the destination's ignore rules; a \
         replica should be a faithful copy",
    ),
];
