//! Flag tables for `kopia maintenance …` commands.

use super::*;

pub(in crate::kopia_flags) const MAINTENANCE_RUN: &[FlagSpec] = &[
    modeled("full", B, "Maintenance:spec.schedule.full"),
    rejected(
        "safety",
        V,
        "`--safety=none` skips the safety margins that protect content still referenced \
         by in-flight snapshots",
        None,
    ),
];

pub(in crate::kopia_flags) const MAINTENANCE_SET: &[FlagSpec] = &[
    modeled("owner", V, "Maintenance:spec.ownership.owner"),
    owned(
        "enable-quick",
        V,
        "the Maintenance CR's schedule decides when maintenance runs; kopia's own \
         scheduler is bypassed",
    ),
    owned(
        "enable-full",
        V,
        "the Maintenance CR's schedule decides when maintenance runs; kopia's own \
         scheduler is bypassed",
    ),
    owned(
        "quick-interval",
        V,
        "the Maintenance CR's schedule decides when maintenance runs",
    ),
    owned(
        "full-interval",
        V,
        "the Maintenance CR's schedule decides when maintenance runs",
    ),
    owned(
        "pause-quick",
        V,
        "pause maintenance by suspending the Maintenance CR's schedule",
    ),
    owned(
        "pause-full",
        V,
        "pause maintenance by suspending the Maintenance CR's schedule",
    ),
    unmodeled(
        "max-retained-log-count",
        V,
        "how many kopia maintenance log sessions the repository keeps",
    ),
    unmodeled(
        "max-retained-log-age",
        V,
        "how long kopia keeps maintenance log sessions",
    ),
    unmodeled(
        "max-retained-log-size-mb",
        V,
        "how much space kopia's maintenance log sessions may use",
    ),
    unmodeled(
        "extend-object-locks",
        V,
        "extends object-lock retention during full maintenance; relevant only to \
         object-locked buckets, whose retention is set via spec.parameters.blobRetention",
    ),
    unmodeled(
        "list-parallelism",
        V,
        "blob-listing parallelism for maintenance; kopia's default is fine",
    ),
];

pub(in crate::kopia_flags) const MAINTENANCE_INFO: &[FlagSpec] = &[owned("json", B, JSON)];
