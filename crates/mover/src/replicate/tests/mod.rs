//! Hermetic tests for the snapshot-replication pure kernels: identity
//! selection (component globs), the migrate post-verify, copy-CR
//! naming/building, and the prune selections. No cluster, no kopia binary.

use super::*;

mod copy_snapshot;
mod expected_and_missing;
mod identity_selection;
mod prune_and_correspondence;

fn entry(
    id: &str,
    user: &str,
    host: &str,
    path: &str,
    start: &str,
    end: &str,
) -> SnapshotListEntry {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "source": { "host": host, "userName": user, "path": path },
        "startTime": start,
        "endTime": end,
        "stats": { "totalSize": 4096, "fileCount": 3 },
    }))
    .expect("entry fixture")
}

fn t(user: &str, host: &str, path: &str) -> IdentityTriple {
    (user.into(), host.into(), path.into())
}

fn matcher(
    username: Option<&str>,
    hostname: Option<&str>,
    source_path: Option<&str>,
) -> IdentityMatcherSpec {
    IdentityMatcherSpec {
        username: username.map(str::to_string),
        hostname: hostname.map(str::to_string),
        source_path: source_path.map(str::to_string),
    }
}

fn ts(s: &str) -> DateTime<Utc> {
    s.parse().expect("timestamp fixture")
}

fn three_entries() -> Vec<SnapshotListEntry> {
    vec![
        entry(
            "s1",
            "mydb",
            "prod",
            "/pvc/mydb",
            "2026-08-01T02:00:00Z",
            "2026-08-01T02:05:00Z",
        ),
        entry(
            "s2",
            "otherdb",
            "prod",
            "/pvc/otherdb",
            "2026-08-01T03:00:00Z",
            "2026-08-01T03:05:00Z",
        ),
        entry(
            "s3",
            "mydb",
            "staging",
            "/pvc/mydb",
            "2026-08-01T04:00:00Z",
            "2026-08-01T04:05:00Z",
        ),
    ]
}
