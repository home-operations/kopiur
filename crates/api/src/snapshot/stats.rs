//! Derived values over [`SnapshotStats`] — the single home both front ends
//! (CLI table, web console) and the controller's metrics read, so a snapshot
//! cannot report two different file counts depending on who drew it.

use super::SnapshotStats;

impl SnapshotStats {
    /// How many files the run considered: `files_new + files_modified +
    /// files_unchanged`, preserving the "unknown != 0" rule — `Some` only when
    /// at least one of the three is recorded (missing ones count as 0), so an
    /// unmeasured count renders/exports as absent rather than a bogus `0`.
    ///
    /// ```
    /// use kopiur_api::snapshot::SnapshotStats;
    ///
    /// assert_eq!(SnapshotStats::default().total_files(), None);
    /// let s = SnapshotStats { files_new: Some(2), files_unchanged: Some(5), ..Default::default() };
    /// assert_eq!(s.total_files(), Some(7));
    /// ```
    pub fn total_files(&self) -> Option<i64> {
        match (self.files_new, self.files_modified, self.files_unchanged) {
            (None, None, None) => None,
            (a, b, c) => Some(a.unwrap_or(0) + b.unwrap_or(0) + c.unwrap_or(0)),
        }
    }
}
