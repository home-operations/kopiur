//! Flag tables for `kopia policy …` commands.

use super::*;

pub(in crate::kopia_flags) const POLICY_SET: &[FlagSpec] = &[
    owned(
        "global",
        B,
        "would rewrite the repository-wide global policy every source inherits, not this \
         policy's source",
    ),
    rejected(
        "inherit",
        V,
        "turning inheritance off cuts this source off from the identity-scope policy \
         Kopiur pins (kopia retention disabled, identical snapshots kept)",
        None,
    ),
    rejected(
        "before-folder-action",
        V,
        ACTIONS,
        Some("SnapshotPolicy:spec.hooks"),
    ),
    rejected(
        "after-folder-action",
        V,
        ACTIONS,
        Some("SnapshotPolicy:spec.hooks"),
    ),
    rejected(
        "before-snapshot-root-action",
        V,
        ACTIONS,
        Some("SnapshotPolicy:spec.hooks"),
    ),
    rejected(
        "after-snapshot-root-action",
        V,
        ACTIONS,
        Some("SnapshotPolicy:spec.hooks"),
    ),
    rejected(
        "action-command-timeout",
        V,
        ACTIONS,
        Some("SnapshotPolicy:spec.hooks"),
    ),
    rejected(
        "action-command-mode",
        V,
        ACTIONS,
        Some("SnapshotPolicy:spec.hooks"),
    ),
    rejected(
        "persist-action-script",
        B,
        ACTIONS,
        Some("SnapshotPolicy:spec.hooks"),
    ),
    modeled(
        "compression",
        V,
        "SnapshotPolicy:spec.compression.compressor",
    ),
    unmodeled(
        "compression-min-size",
        V,
        "size floor for attempting compression; kopia's default compresses everything",
    ),
    unmodeled(
        "compression-max-size",
        V,
        "size ceiling for attempting compression; kopia's default has none",
    ),
    unmodeled(
        "add-only-compress",
        V,
        "restricts compression to listed extensions; kopia's default compresses all",
    ),
    rejected("remove-only-compress", V, REPLACED, None),
    rejected("clear-only-compress", B, REPLACED, None),
    modeled(
        "add-never-compress",
        V,
        "SnapshotPolicy:spec.compression.neverCompress",
    ),
    rejected(
        "remove-never-compress",
        V,
        REPLACED,
        Some("SnapshotPolicy:spec.compression.neverCompress"),
    ),
    rejected(
        "clear-never-compress",
        B,
        REPLACED,
        Some("SnapshotPolicy:spec.compression.neverCompress"),
    ),
    unmodeled(
        "metadata-compression",
        V,
        "compression for kopia's own metadata; kopia's default is fine",
    ),
    rejected(
        "splitter",
        V,
        "the object splitter is a repository property; a per-source override defeats \
         deduplication against every other source",
        Some("Repository:spec.create.splitter"),
    ),
    modeled(
        "ignore-file-errors",
        V,
        "SnapshotPolicy:spec.errorHandling.ignoreFileErrors",
    ),
    modeled(
        "ignore-dir-errors",
        V,
        "SnapshotPolicy:spec.errorHandling.ignoreDirErrors",
    ),
    modeled(
        "ignore-unknown-types",
        V,
        "SnapshotPolicy:spec.errorHandling.ignoreUnknownTypes",
    ),
    modeled("add-ignore", V, "SnapshotPolicy:spec.files.ignoreRules"),
    rejected(
        "remove-ignore",
        V,
        REPLACED,
        Some("SnapshotPolicy:spec.files.ignoreRules"),
    ),
    rejected(
        "clear-ignore",
        B,
        REPLACED,
        Some("SnapshotPolicy:spec.files.ignoreRules"),
    ),
    unmodeled(
        "add-dot-ignore",
        V,
        "names extra `.kopiaignore`-style files to honor inside the source",
    ),
    rejected("remove-dot-ignore", V, REPLACED, None),
    rejected("clear-dot-ignore", B, REPLACED, None),
    unmodeled(
        "max-file-size",
        V,
        "skips files above a size; kopia's default backs up every file",
    ),
    unmodeled(
        "one-file-system",
        V,
        "stays on the source's filesystem; a mover's source mount is one filesystem \
         already unless the volume nests mounts",
    ),
    modeled(
        "ignore-cache-dirs",
        V,
        "SnapshotPolicy:spec.files.ignoreCacheDirs",
    ),
    unmodeled("log-dir-snapshotted", V, LOG_DETAIL),
    unmodeled("log-dir-ignored", V, LOG_DETAIL),
    unmodeled("log-entry-snapshotted", V, LOG_DETAIL),
    unmodeled("log-entry-ignored", V, LOG_DETAIL),
    unmodeled("log-entry-cache-hit", V, LOG_DETAIL),
    unmodeled("log-entry-cache-miss", V, LOG_DETAIL),
    rejected(
        "keep-latest",
        V,
        KEEP,
        Some("SnapshotPolicy:spec.retention"),
    ),
    rejected(
        "keep-hourly",
        V,
        KEEP,
        Some("SnapshotPolicy:spec.retention"),
    ),
    rejected("keep-daily", V, KEEP, Some("SnapshotPolicy:spec.retention")),
    rejected(
        "keep-weekly",
        V,
        KEEP,
        Some("SnapshotPolicy:spec.retention"),
    ),
    rejected(
        "keep-monthly",
        V,
        KEEP,
        Some("SnapshotPolicy:spec.retention"),
    ),
    rejected(
        "keep-annual",
        V,
        KEEP,
        Some("SnapshotPolicy:spec.retention"),
    ),
    modeled(
        "ignore-identical-snapshots",
        V,
        "SnapshotPolicy:spec.files.ignoreIdenticalSnapshots",
    ),
    rejected(
        "snapshot-interval",
        V,
        SCHEDULER,
        Some("SnapshotSchedule:spec.schedule"),
    ),
    rejected(
        "snapshot-time",
        V,
        SCHEDULER,
        Some("SnapshotSchedule:spec.schedule"),
    ),
    rejected(
        "snapshot-time-crontab",
        V,
        SCHEDULER,
        Some("SnapshotSchedule:spec.schedule"),
    ),
    rejected(
        "run-missed",
        V,
        SCHEDULER,
        Some("SnapshotSchedule:spec.schedule"),
    ),
    rejected(
        "manual",
        B,
        SCHEDULER,
        Some("SnapshotSchedule:spec.schedule"),
    ),
    rejected(
        "enable-volume-shadow-copy",
        V,
        "Windows Volume Shadow Copy; movers run Linux",
        Some("SnapshotPolicy:spec.copyMethod"),
    ),
    modeled(
        "max-parallel-file-reads",
        V,
        "SnapshotPolicy:spec.upload.maxParallelFileReads",
    ),
    modeled(
        "max-parallel-snapshots",
        V,
        "SnapshotPolicy:spec.upload.maxParallelSnapshots",
    ),
    unmodeled(
        "parallel-upload-above-size-mib",
        V,
        "splits large files into parallel uploads; kopia's default threshold is fine",
    ),
];

pub(in crate::kopia_flags) const POLICY_DELETE: &[FlagSpec] = &[
    owned(
        "global",
        B,
        "Kopiur only ever deletes the per-source policy it owns, never the global one",
    ),
    short(
        owned("dry-run", B, "Kopiur's delete must actually delete"),
        'n',
    ),
];

pub(in crate::kopia_flags) const POLICY_SHOW: &[FlagSpec] =
    &[owned("global", B, ROOT_TARGET), owned("json", B, JSON)];

pub(in crate::kopia_flags) const POLICY_LIST: &[FlagSpec] = &[owned("json", B, JSON)];

pub(in crate::kopia_flags) const POLICY_EXPORT: &[FlagSpec] = &[
    owned("to-file", V, "Kopiur reads the policies from stdout"),
    owned("overwrite", B, "Kopiur writes no file"),
    owned(
        "global",
        B,
        "Kopiur exports every policy, and picks from those",
    ),
];

pub(in crate::kopia_flags) const POLICY_IMPORT: &[FlagSpec] = &[
    owned("from-file", V, "Kopiur passes the policies on stdin"),
    owned(
        "allow-unknown-fields",
        B,
        "both sides run the same kopia, so a field it does not know is an error",
    ),
    rejected(
        "delete-other-policies",
        B,
        "would delete the destination's policies that Kopiur did not copy, its own retention \
         pins included",
        None,
    ),
    owned(
        "global",
        B,
        "the imported document names its targets, the global policy included",
    ),
];
