use super::*;

#[test]
fn writes_an_executable_with_exact_contents() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shim.sh");
    let body = "#!/bin/sh\necho \"$@\"\n";
    write_executable(&path, body);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
    let out = Command::new(&path).arg("hi").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hi\n");
}

/// The builder's output is exactly what kopia's JSON for the same entry parses
/// to — defaults and every setter.
#[test]
fn entry_builder_defaults_round_trip_through_serde() {
    let parsed: crate::SnapshotListEntry = serde_json::from_value(serde_json::json!({
        "id": "k1",
        "source": { "host": "h", "userName": "u", "path": "/data" },
        "startTime": DEFAULT_ENTRY_TIME,
        "endTime": DEFAULT_ENTRY_TIME,
    }))
    .unwrap();
    assert_eq!(entry("k1").build(), parsed);

    let parsed: crate::SnapshotListEntry = serde_json::from_value(serde_json::json!({
        "id": "k2",
        "source": { "host": "prod", "userName": "mydb", "path": "/pvc/mydb" },
        "startTime": "2026-06-01T00:00:00Z",
        "endTime": "2026-06-01T00:01:00Z",
        "stats": { "totalSize": 4096, "fileCount": 3 },
        "rootEntry": { "name": "mydb", "type": "d", "obj": "k111" },
        "incomplete": "checkpoint",
    }))
    .unwrap();
    let built = entry("k2")
        .source("mydb", "prod", "/pvc/mydb")
        .start("2026-06-01T00:00:00Z")
        .end("2026-06-01T00:01:00Z")
        .size(4096)
        .files(3)
        .root("mydb", "k111")
        .incomplete("checkpoint")
        .build();
    assert_eq!(built, parsed);
    let round: crate::SnapshotListEntry =
        serde_json::from_value(serde_json::to_value(&built).unwrap()).unwrap();
    assert_eq!(round, built);
}

/// The shared fake-kopia shim runs its script through the real client.
#[tokio::test]
async fn shim_client_runs_script() {
    let s = shim("#!/bin/sh\necho ok\n");
    assert!(s.path().ends_with("kopia-shim.sh"));
    let mut sink: Vec<u8> = Vec::new();
    s.session()
        .stream_session_cmd(&crate::SessionCmd::SnapshotListJson, &mut sink)
        .await
        .unwrap();
    assert_eq!(String::from_utf8(sink).unwrap(), "ok\n");
}
