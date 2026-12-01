//! Terminal status bodies for snapshot, pin and restore runs, the progress
//! heartbeat, and the captured log tail.

use super::*;

#[test]
fn unchanged_backup_reports_success_with_no_manifest() {
    // #351. Three things must all hold at once, and each is load-bearing:
    let start = ts();
    let end = start + chrono::Duration::seconds(9);
    let u = StatusUpdate::unchanged_backup(start, end);

    // 1. A distinct terminal phase, not `Succeeded`. Reporting Succeeded
    //    would send the controller looking for "its" snapshot, and the
    //    newest one matching this identity belongs to the PREVIOUS CR.
    assert_eq!(u.phase.as_deref(), Some("Unchanged"));

    // 2. NO snapshot block — this run owns no kopia manifest, so it must not
    //    record an id it could later delete from under its owner.
    assert!(
        u.snapshot.is_none(),
        "an Unchanged run must not claim a kopia snapshot id"
    );
    assert!(u.stats.is_none(), "no manifest means no stats to report");

    // 3. Timing IS present. Without an endTime the policy's last-backup
    //    timestamp never advances and KopiurBackupStale pages for a source
    //    that is simply not changing.
    let t = u.timing.as_ref().expect("timing present");
    assert_eq!(t.end_time.as_deref(), Some(end.to_rfc3339()).as_deref());
    assert_eq!(t.duration_seconds, Some(9));

    assert!(u.failure.is_none(), "a dedupe is not a failure");
}

#[test]
fn succeeded_backup_update() {
    let json = r#"{
            "id":"snap1","source":{"host":"h","userName":"u","path":"/p"},
            "startTime":"2026-06-02T03:13:59Z","endTime":"2026-06-02T03:14:00Z",
            "rootEntry":{"name":"p","type":"d","obj":"k1","summ":{"size":42,"files":3}}
        }"#;
    let r: SnapshotCreateResult = serde_json::from_str(json).unwrap();
    let u = StatusUpdate::succeeded_backup(&r, ts());
    assert_eq!(u.phase.as_deref(), Some("Succeeded"));
    // The snapshot MUST serialize as the nested CRD shape
    // `status.snapshot.kopiaSnapshotID`, or the API server prunes it (the bug
    // that left object-store backups Succeeded with no snapshot id).
    let snap = u.snapshot.as_ref().expect("snapshot present");
    assert_eq!(snap.kopia_snapshot_id, "snap1");
    assert_eq!(snap.identity.username, "u");
    assert_eq!(snap.identity.hostname, "h");
    let body = u.as_patch_body();
    assert_eq!(body["status"]["snapshot"]["kopiaSnapshotID"], "snap1");
    assert!(
        body["status"].get("snapshotId").is_none(),
        "flat snapshotId leaked; the API server would prune it"
    );
    assert_eq!(u.stats.as_ref().unwrap().size_bytes, Some(42));
    assert_eq!(u.stats.as_ref().unwrap().files_new, Some(3));
    // A clean snapshot has no excluded entries → filesFailed stays absent.
    assert_eq!(u.stats.as_ref().unwrap().files_failed, None);
    assert!(u.timing.is_some());
    assert!(u.failure.is_none());
    // No description recorded → the field is elided from the PATCH entirely.
    assert!(snap.description.is_none());
    assert!(body["status"]["snapshot"].get("description").is_none());
}

#[test]
fn succeeded_backup_surfaces_the_kopia_description() {
    // `snapshot create --description` comes back on the create result; the
    // status PATCH must carry it under the CRD's `status.snapshot.description`.
    let json = r#"{
            "id":"snap3","source":{"host":"h","userName":"u","path":"/p"},
            "description":"pre-upgrade snapshot",
            "startTime":"2026-06-02T03:13:59Z","endTime":"2026-06-02T03:14:00Z"
        }"#;
    let r: SnapshotCreateResult = serde_json::from_str(json).unwrap();
    let u = StatusUpdate::succeeded_backup(&r, ts());
    assert_eq!(
        u.as_patch_body()["status"]["snapshot"]["description"],
        "pre-upgrade snapshot"
    );
}

#[test]
fn succeeded_backup_surfaces_excluded_entry_count() {
    // ignore-file-errors path: exit 0, numFailed 0, but summ.errors[] lists the
    // skipped entries → the backup is incomplete and `filesFailed` carries the count.
    let json = r#"{
            "id":"snap2","source":{"host":"h","userName":"u","path":"/pvc"},
            "startTime":"2026-06-02T03:13:59Z","endTime":"2026-06-02T03:14:00Z",
            "rootEntry":{"name":"pvc","type":"d","obj":"k1","summ":{"size":7,"files":2,"numFailed":0,
                "errors":[
                    {"path":"secret_dir","error":"unable to read directory: permission denied"},
                    {"path":"topsecret.txt","error":"unable to open file: permission denied"}
                ]}}
        }"#;
    let r: SnapshotCreateResult = serde_json::from_str(json).unwrap();
    let u = StatusUpdate::succeeded_backup(&r, ts());
    assert_eq!(u.phase.as_deref(), Some("Succeeded"));
    assert_eq!(
        u.stats.as_ref().unwrap().files_failed,
        Some(2),
        "the count of EXCLUDED source entries must ride on status.stats.filesFailed"
    );
    assert_eq!(u.as_patch_body()["status"]["stats"]["filesFailed"], 2);
}

#[test]
fn succeeded_pin_restamps_snapshot_id_only() {
    // After a pin, kopia rewrote the manifest id; the pin update must carry
    // the CURRENT id under the nested CRD shape so the finalizer delete and
    // snapshotRef restore target the live manifest — and ONLY status.snapshot
    // (no timing/stats) so the Merge PATCH never disturbs create-time fields,
    // and status.pinned stays the controller's to write (no two-writer churn).
    let info = SnapshotInfo {
        kopia_snapshot_id: "b2037e14".into(),
        identity: ResolvedIdentity {
            username: "home-wyoming-whisper".into(),
            hostname: "home".into(),
            source_path: Some("/pvc/wyoming-whisper".into()),
        },
        description: None,
    };
    let u = StatusUpdate::succeeded_pin(info, ts());
    assert_eq!(u.phase.as_deref(), Some("Succeeded"));
    let body = u.as_patch_body();
    assert_eq!(body["status"]["snapshot"]["kopiaSnapshotID"], "b2037e14");
    assert_eq!(
        body["status"]["snapshot"]["identity"]["sourcePath"],
        "/pvc/wyoming-whisper"
    );
    // Disjoint subtrees: the pin update must NOT touch timing/stats/pinned.
    assert!(u.timing.is_none());
    assert!(u.stats.is_none());
    assert!(body["status"].get("timing").is_none());
    assert!(body["status"].get("stats").is_none());
    assert!(body["status"].get("pinned").is_none());
    assert!(u.failure.is_none());
}

#[test]
fn restore_terminal_phase_is_completed_not_succeeded() {
    // Regression: the mover used `succeeded()` ("Succeeded") for restores,
    // but the Restore CRD enum only allows "Completed", so the status PATCH
    // was rejected 422 and every restore flooded the controller logs. The
    // restore terminal phase MUST match RestorePhase::Completed.
    let u = StatusUpdate::completed("k1f1ec0a8", ts());
    assert_eq!(u.phase.as_deref(), Some("Completed"));
    assert_eq!(u.phase.as_deref(), Some(RestorePhase::Completed.label()));
    assert_ne!(u.phase.as_deref(), Some(MoverPhase::Succeeded.as_str()));
    assert!(u.failure.is_none());
    assert!(u.snapshot.is_none());
    let body = u.as_patch_body();
    assert_eq!(body["status"]["phase"], "Completed");
    // The restored snapshot id is surfaced on logTail (the exact CRD field
    // name — a drifting name would be pruned by the API server).
    assert_eq!(
        body["status"]["logTail"],
        "Restore completed: snapshot k1f1ec0a8"
    );
}

#[test]
fn completed_resolved_pins_status_resolved_for_in_job_resolution() {
    // The object-store in-Job path: the mover resolved the snapshot itself, so
    // it must pin status.resolved (the controller couldn't list the backend).
    let identity = ResolvedIdentity {
        username: "restore".into(),
        hostname: "prod".into(),
        source_path: Some("/pvc/db".into()),
    };
    let u = StatusUpdate::completed_resolved("k9", identity, ts());
    assert_eq!(u.phase.as_deref(), Some("Completed"));
    let body = u.as_patch_body();
    // The exact CRD `status.resolved` field names, or the API server prunes them.
    assert_eq!(body["status"]["resolved"]["resolution"], "Snapshot");
    assert_eq!(body["status"]["resolved"]["kopiaSnapshotID"], "k9");
    assert_eq!(
        body["status"]["resolved"]["identity"]["sourcePath"],
        "/pvc/db"
    );
    assert!(body["status"]["resolved"]["pinnedAt"].is_string());
    assert_eq!(body["status"]["logTail"], "Restore completed: snapshot k9");
}

#[test]
fn completed_empty_pins_no_snapshot_outcome() {
    // Deploy-or-restore with no match under Continue: pin NoSnapshot so a
    // later-appearing snapshot can never silently retarget the Restore.
    let u = StatusUpdate::completed_empty(ts());
    assert_eq!(u.phase.as_deref(), Some("Completed"));
    let body = u.as_patch_body();
    assert_eq!(body["status"]["resolved"]["resolution"], "NoSnapshot");
    assert!(body["status"]["resolved"].get("kopiaSnapshotID").is_none());
    assert!(
        body["status"]["logTail"]
            .as_str()
            .unwrap()
            .contains("deploy-or-restore")
    );
}

#[test]
fn failed_update_carries_block() {
    let err = KopiaError::EmptyOutput {
        context: "snapshot create result".into(),
        stderr_tail: String::new(),
    };
    let u = StatusUpdate::failed(&err, ts());
    assert_eq!(u.phase.as_deref(), Some("Failed"));
    assert!(u.failure.is_some());
    assert_eq!(u.failure.unwrap().kopia_error_class, "Unknown");
}

#[test]
fn patch_body_wraps_under_status() {
    let u = StatusUpdate::succeeded(ts());
    let body = u.as_patch_body();
    assert_eq!(body["status"]["phase"], "Succeeded");
}

#[test]
fn progress_heartbeat_carries_no_phase() {
    // Regression (the Restore "Running" 422): the periodic heartbeat used to
    // hardcode phase: "Running", valid for SnapshotPhase but rejected by the
    // RestorePhase enum, so every restore flooded the controller logs. The
    // heartbeat MUST NOT assert a phase at all — the controller owns every
    // in-flight phase — so the update can never be invalid for ANY CR.
    let u = StatusUpdate::progress(ts());
    assert_eq!(u.phase, None);
    let body = u.as_patch_body();
    assert!(
        body["status"].get("phase").is_none(),
        "the progress heartbeat must omit phase entirely"
    );
    // It also never sets terminal fields (the status-churn rule).
    assert!(body["status"].get("logTail").is_none());
    assert!(body["status"].get("failure").is_none());
}

#[test]
fn capped_tail_keeps_the_last_bytes_on_char_and_line_boundaries() {
    use kopiur_api::common::MAX_LOG_TAIL_BYTES;
    // Under the cap: passthrough.
    assert_eq!(capped_tail("short"), "short");
    // Exactly at the cap: passthrough.
    let exact = "x".repeat(MAX_LOG_TAIL_BYTES);
    assert_eq!(capped_tail(&exact), exact);
    // Over the cap: keeps the LAST bytes (the newest output), bounded.
    let over = format!("{}{}", "a".repeat(MAX_LOG_TAIL_BYTES), "tail-marker");
    let capped = capped_tail(&over);
    assert!(capped.len() <= MAX_LOG_TAIL_BYTES);
    assert!(capped.ends_with("tail-marker"));
    // Multi-byte char straddling the cut: never panics, stays valid UTF-8.
    let snowmen = "☃".repeat(MAX_LOG_TAIL_BYTES); // 3 bytes each
    let capped = capped_tail(&snowmen);
    assert!(capped.len() <= MAX_LOG_TAIL_BYTES);
    assert!(capped.chars().all(|c| c == '☃'));
    // A newline shortly after the cut: the tail starts on a whole line
    // (a partial first line is dropped when a full one follows close by).
    let payload = format!("fresh line{}", "x".repeat(MAX_LOG_TAIL_BYTES - 60));
    let lines = format!("{}\n{}", "junk".repeat(2000), payload);
    assert!(capped_tail(&lines).starts_with("fresh line"));
}

#[test]
fn terminal_updates_carry_log_tail_with_the_exact_crd_field_name() {
    // Success: the documented `Snapshot created: <id>` line (ADR §3.4),
    // serialized as `logTail` — the CRD's field name. A drifting name is
    // silently pruned by the API server (regression guard).
    let json = r#"{
            "id":"snap1","source":{"host":"h","userName":"u","path":"/p"},
            "startTime":"2026-06-02T03:13:59Z","endTime":"2026-06-02T03:14:00Z",
            "rootEntry":{"name":"p","type":"d","obj":"k1","summ":{"size":42,"files":3}}
        }"#;
    let r: SnapshotCreateResult = serde_json::from_str(json).unwrap();
    let body = StatusUpdate::succeeded_backup(&r, ts()).as_patch_body();
    assert_eq!(body["status"]["logTail"], "Snapshot created: snap1");

    // Failure: logTail carries the actionable message + kopia stderr tail,
    // alongside the structured failure block.
    let err = KopiaError::NonZeroExit {
        args: "repository connect".into(),
        code: Some(1),
        class: KopiaErrorClass::AuthFailure,
        stderr_tail: "invalid repository password".into(),
    };
    let body = StatusUpdate::failed(&err, ts()).as_patch_body();
    let tail = body["status"]["logTail"].as_str().unwrap();
    assert!(tail.contains("invalid repository password"), "{tail}");
    assert_eq!(
        body["status"]["failure"]["kopiaErrorClass"], "AuthFailure",
        "the structured failure block must land under the CRD's field names"
    );

    // Progress updates never set logTail (it is written once, at the
    // terminal transition — the status-churn rule).
    let body = StatusUpdate::progress(ts()).as_patch_body();
    assert!(body["status"].get("logTail").is_none());
}

#[test]
fn log_only_reporter_never_carries_a_kube_client() {
    // The whole point of `log_only`: no kube client is ever built, so
    // `.report()`/`.pin_resolved()` can only ever log — never PATCH —
    // regardless of whether a client happens to be reachable in-cluster.
    // (RBAC is deliberately not granted for this target, e.g.
    // SnapshotDeleteBatch's targetRef names the Job itself.)
    let target = workspec::TargetRef {
        api_version: "kopiur.home-operations.com/v1alpha1".into(),
        kind: "SnapshotDeleteBatch".into(),
        name: "prune-job".into(),
        namespace: "backups".into(),
        claim_key: None,
    };
    let reporter = StatusReporter::log_only(target.clone());
    assert!(reporter.inner.is_none());
    assert_eq!(reporter.target.name, target.name);
    assert_eq!(reporter.target.kind, target.kind);
}

#[test]
fn split_api_version_grouped() {
    assert_eq!(
        split_api_version("kopiur.home-operations.com/v1alpha1"),
        (
            "kopiur.home-operations.com".to_string(),
            "v1alpha1".to_string()
        )
    );
}

#[test]
fn split_api_version_core() {
    assert_eq!(split_api_version("v1"), (String::new(), "v1".to_string()));
}
