//! **Pure** pieces of the verify flow, split out of the binary so they are
//! unit-testable and reachable from the real-kopia integration tests
//! (`tests/integration_verify_coverage.rs`).

/// **Pure.** The quick tier's `successExpr` environment derived from the newest
/// snapshot manifest for its identity: `(stats, snapshot id)`.
///
/// `kopia snapshot verify` reports no machine-readable file/byte counts of its
/// own, so a healthy quick verify of a non-empty snapshot satisfies the common
/// `stats.files > 0` predicate from the manifest instead of always failing on a
/// hardcoded 0. `stats.files` is the number of files the snapshot HOLDS
/// ([`kopiur_kopia::SnapshotListEntry::files_in_snapshot`]), including files
/// kopia served from cache. `errors` is 0 — a passing verify found no integrity errors.
/// Counts saturate rather than wrap, so an absurd manifest cannot make a
/// predicate read a small number.
///
/// Deliberately takes the manifest that WAS found. "No manifest for this
/// identity" is not an environment to report, it is a terminal verdict
/// (`VerifyError::VerifyNoSnapshot`): `kopia snapshot verify --sources` exits 0
/// when its filter matches ZERO manifests, so reporting success there stamps
/// `status.lastVerified` for a source path the repository holds no snapshot for
/// — the #456 false pass.
pub fn quick_coverage(entry: kopiur_kopia::SnapshotListEntry) -> (kopiur_api::VerifyStats, String) {
    (
        kopiur_api::VerifyStats {
            // Files IN the snapshot — never `stats.file_count`, which counts
            // only files kopia re-read and is 0 for an unchanged source (#646).
            files: i64::try_from(entry.files_in_snapshot()).unwrap_or(i64::MAX),
            bytes: i64::try_from(entry.stats.total_size).unwrap_or(i64::MAX),
            errors: 0,
        },
        entry.id,
    )
}

#[cfg(test)]
mod tests;
