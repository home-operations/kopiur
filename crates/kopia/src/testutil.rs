//! Test support for code that runs a fake `kopia` through the real
//! [`KopiaClient`](crate::KopiaClient) subprocess path. Compiled for this
//! crate's own tests and behind the `testutil` feature for downstream crates'
//! tests — never enable it in a shipped binary.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use chrono::{DateTime, Utc};

use crate::{DirectClient, KopiaClient, RootEntry, SnapshotListEntry, SnapshotSource};

/// Create `path` as an executable (0755) file holding `contents`, WITHOUT this
/// process ever holding a writable fd to it.
///
/// Why not `std::fs::write` + `set_permissions`: tests run on many threads, and
/// another test spawning its own subprocess forks this whole process. A fork
/// that lands while the writer fd is open hands the child a copy of it, and
/// that copy lives until the child execs (`O_CLOEXEC` only closes it AT exec).
/// If this test execs its shim in that window, the kernel sees an open writer
/// and fails with ETXTBSY ("Text file busy"). [`KopiaClient`](crate::KopiaClient)
/// retries that errno briefly, but a loaded machine can keep a forked child
/// between fork and exec longer than the retry budget, which is the flake this
/// helper exists to remove.
///
/// Here a short-lived `/bin/sh` child does the write and the chmod, so the
/// writer only ever exists inside that child, and it is gone once we have
/// waited for the child. Forks by other test threads copy only this process's
/// fds, so they can never inherit a writer to the file.
///
/// # Panics
/// If `/bin/sh` cannot be run or the write fails. This is test support, and a
/// shim that was not written must fail the test loudly.
pub fn write_executable(path: &Path, contents: &str) {
    let mut child = Command::new("/bin/sh")
        .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("spawn /bin/sh to write the shim");
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(contents.as_bytes())
        .expect("write shim contents to /bin/sh");
    // The stdin handle was dropped above, so `cat` sees EOF and exits.
    let status = child.wait().expect("wait for the shim writer");
    assert!(
        status.success(),
        "writing shim {} failed: {status}",
        path.display()
    );
}

/// A fake `kopia` binary: an executable shell script in its own tempdir. The
/// tempdir lives as long as the `Shim`, so the script outlives the test body.
pub struct Shim {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl Shim {
    /// The shim script's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A [`KopiaClient`] whose binary is this shim, with no other settings.
    pub fn client(&self) -> KopiaClient {
        KopiaClient::builder().binary(self.path.clone()).build()
    }

    /// A session on [`Self::client`] that never connected, for tests of what happens
    /// after the connect. The shim sees no `repository connect`. Use
    /// [`ReadSession::assume_connected`](crate::ReadSession::assume_connected) or
    /// [`WriteSession::assume_connected`](crate::WriteSession::assume_connected) for
    /// the other kinds of session.
    pub fn session(&self) -> DirectClient {
        DirectClient::assume_connected(&self.client())
    }
}

/// Write `script` as a fake kopia (`kopia-shim.sh`) into a fresh tempdir. Written
/// via [`write_executable`], so a sibling test's fork can never hold a writer to
/// it (the ETXTBSY flake).
pub fn shim(script: &str) -> Shim {
    shim_in(
        tempfile::tempdir().expect("create a tempdir for the shim"),
        script,
    )
}

/// [`shim`], into a tempdir the caller already made — for a script that must
/// name a sibling file (e.g. a call log) living beside it.
pub fn shim_in(dir: tempfile::TempDir, script: &str) -> Shim {
    let path = dir.path().join("kopia-shim.sh");
    write_executable(&path, script);
    Shim { _dir: dir, path }
}

/// The default time an [`EntryBuilder`] entry starts and ends at.
pub const DEFAULT_ENTRY_TIME: &str = "2026-01-01T00:00:00Z";

/// Start an [`EntryBuilder`] for a `snapshot list` entry with manifest id `id`.
pub fn entry(id: &str) -> EntryBuilder {
    let at = rfc3339(DEFAULT_ENTRY_TIME);
    EntryBuilder(SnapshotListEntry {
        id: id.to_string(),
        source: SnapshotSource {
            host: "h".into(),
            user_name: "u".into(),
            path: "/data".into(),
        },
        description: String::new(),
        start_time: at,
        end_time: at,
        stats: Default::default(),
        root_entry: None,
        retention_reason: Vec::new(),
        tags: Default::default(),
        incomplete: None,
    })
}

/// Builds a [`SnapshotListEntry`] fixture field by field, so a field added to the
/// model breaks one builder rather than every test module's struct literal.
///
/// Defaults: source `u@h:/data`, start = end = [`DEFAULT_ENTRY_TIME`], everything
/// else empty/zero.
#[must_use]
pub struct EntryBuilder(SnapshotListEntry);

impl EntryBuilder {
    /// The `user@host:path` identity.
    pub fn source(mut self, user: &str, host: &str, path: &str) -> Self {
        self.0.source = SnapshotSource {
            host: host.into(),
            user_name: user.into(),
            path: path.into(),
        };
        self
    }

    /// Start AND end at the same RFC 3339 instant.
    pub fn at(self, rfc: &str) -> Self {
        let t = rfc3339(rfc);
        self.times(t, t)
    }

    /// Start time (RFC 3339).
    pub fn start(mut self, rfc: &str) -> Self {
        self.0.start_time = rfc3339(rfc);
        self
    }

    /// End time (RFC 3339).
    pub fn end(mut self, rfc: &str) -> Self {
        self.0.end_time = rfc3339(rfc);
        self
    }

    /// Start and end as already-computed instants.
    pub fn times(mut self, start: DateTime<Utc>, end: DateTime<Utc>) -> Self {
        self.0.start_time = start;
        self.0.end_time = end;
        self
    }

    /// A directory root entry named `name` with object id `obj`.
    pub fn root(mut self, name: &str, obj: &str) -> Self {
        self.0.root_entry = Some(RootEntry {
            name: name.into(),
            entry_type: "d".into(),
            obj: obj.into(),
            summary: None,
        });
        self
    }

    /// `stats.totalSize`.
    pub fn size(mut self, bytes: u64) -> Self {
        self.0.stats.total_size = bytes;
        self
    }

    /// `stats.fileCount`.
    pub fn files(mut self, count: u64) -> Self {
        self.0.stats.file_count = count;
        self
    }

    /// kopia's `IncompleteReason` (e.g. `checkpoint`).
    pub fn incomplete(mut self, reason: &str) -> Self {
        self.0.incomplete = Some(reason.into());
        self
    }

    /// The finished entry.
    pub fn build(self) -> SnapshotListEntry {
        self.0
    }
}

fn rfc3339(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .unwrap_or_else(|e| panic!("fixture time {s:?} is not RFC 3339: {e}"))
        .with_timezone(&Utc)
}

#[cfg(test)]
mod tests;
