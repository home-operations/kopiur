use super::*;

fn job(name: &str, owner_uid: Option<&str>, created: &str) -> Job {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": name,
            "namespace": "media",
            "creationTimestamp": created,
            "ownerReferences": owner_uid.map(|uid| vec![serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Snapshot",
                "name": "s",
                "uid": uid
            })]),
        }
    }))
    .unwrap()
}

fn pod(name: &str, created: &str) -> Pod {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": { "name": name, "namespace": "media", "creationTimestamp": created }
    }))
    .unwrap()
}

#[test]
fn newest_owned_job_wins_and_foreign_jobs_are_ignored() {
    let jobs = vec![
        job("attempt-1", Some("uid-1"), "2026-06-11T03:00:00Z"),
        job("attempt-2", Some("uid-1"), "2026-06-11T04:00:00Z"),
        job("other-cr", Some("uid-2"), "2026-06-11T05:00:00Z"),
        job("unowned", None, "2026-06-11T06:00:00Z"),
    ];
    let picked = newest_job_owned_by(jobs, "uid-1").unwrap();
    assert_eq!(picked.metadata.name.as_deref(), Some("attempt-2"));
    assert!(newest_job_owned_by(vec![], "uid-1").is_none());
}

#[test]
fn newest_pod_picks_latest_attempt() {
    let pods = vec![
        pod("p-old", "2026-06-11T03:00:00Z"),
        pod("p-new", "2026-06-11T03:10:00Z"),
    ];
    assert_eq!(
        newest_pod(pods).unwrap().metadata.name.as_deref(),
        Some("p-new")
    );
}

#[test]
fn gone_fallback_is_honest_about_rotation_and_shows_the_tail() {
    let failure = kopiur_api::common::FailureBlock {
        kopia_error_class: "AuthFailure".into(),
        message: "creds rejected".into(),
        stderr_tail: Some("denied".into()),
        exit_code: Some(1),
        retry_recommended: false,
        op: None,
    };
    let top = |tail: Option<&str>, failure: Option<&kopiur_api::common::FailureBlock>| {
        vec![RecordedTail {
            scope: None,
            log_tail: tail.map(str::to_string),
            failure: failure.cloned(),
        }]
    };
    let text = gone_fallback("snapshot", "s", &top(Some("tail lines"), Some(&failure)));
    assert!(text.contains("no longer exist"));
    assert!(text.contains("garbage-collected"));
    assert!(text.contains("failure (AuthFailure): creds rejected"));
    assert!(text.contains("--- log tail ---\ntail lines"));
    assert!(!text.contains("=== claim"), "top-level: no claim headers");

    let empty = gone_fallback("restore", "r", &top(None, None));
    assert!(empty.contains("no logTail recorded"));
}

/// `logs restore` follows the central pin only for a restore that hands
/// its volume over: a populator, or a `target.pvc` created as a claim.
#[test]
fn only_a_handover_restore_is_looked_up_in_the_operator_namespace() {
    let restore = |target: serde_json::Value, status: serde_json::Value| -> Restore {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Restore",
            "metadata": { "name": "r", "namespace": "billing" },
            "spec": {
                "source": { "snapshotRef": { "name": "nightly" } },
                "target": target,
            },
            "status": status,
        }))
        .unwrap()
    };
    let pinned = serde_json::json!({ "execution": { "namespace": "kopiur-system" } });
    let pinned_with_claim = serde_json::json!({
        "execution": { "namespace": "kopiur-system" },
        "claims": { "restored": { "phase": "Populated" } },
    });
    let pvc = serde_json::json!({ "pvc": { "name": "restored", "capacity": "1Gi" } });

    assert_eq!(
        central_restore_namespace(&restore(
            serde_json::json!({ "populator": {} }),
            pinned.clone()
        ))
        .as_deref(),
        Some("kopiur-system")
    );
    // `target.pvc` handed over: it tracks its claim.
    assert_eq!(
        central_restore_namespace(&restore(pvc.clone(), pinned_with_claim.clone())).as_deref(),
        Some("kopiur-system")
    );
    // A direct `target.pvc` restore that still carries a pin from before a
    // target edit: its Job is beside the Restore.
    assert_eq!(
        central_restore_namespace(&restore(pvc, pinned.clone())),
        None
    );
    assert_eq!(
        central_restore_namespace(&restore(
            serde_json::json!({ "pvcRef": { "name": "existing" } }),
            pinned_with_claim
        )),
        None
    );
    // No pin: in the Restore's own namespace.
    assert_eq!(
        central_restore_namespace(&restore(
            serde_json::json!({ "populator": {} }),
            serde_json::json!({})
        )),
        None
    );
}

/// Review wave 2, finding 8: `kubectl kopiur logs restore X` falls back to
/// the CLAIMS' recorded tails for a fanned-out populator, one section per
/// claim; a direct restore (no claims) keeps the top-level pair.
#[test]
fn restore_gone_fallback_shows_each_claims_own_tail() {
    let status: kopiur_api::RestoreStatus = serde_json::from_value(serde_json::json!({
        "phase": "Failed",
        "claims": {
            "data": { "phase": "Populated", "reason": "RestoreSucceeded",
                      "logTail": "data: restored 12 files" },
            "logs": {
                "phase": "Failed", "reason": "MoverJobFailed",
                "failure": { "kopiaErrorClass": "PermissionDenied",
                             "message": "cannot write /data",
                             "retryRecommended": false,
                             "stderrTail": "ERROR permission denied" },
                "logTail": "logs: restore failed"
            },
            "cache": { "phase": "Pending", "reason": "AwaitingPodSchedule" }
        }
    }))
    .unwrap();
    let tails = restore_recorded_tails(Some(&status));
    assert_eq!(
        tails.iter().map(|t| t.scope.as_deref()).collect::<Vec<_>>(),
        [Some("cache"), Some("data"), Some("logs")]
    );
    let text = gone_fallback("restore", "app", &tails);
    assert_eq!(
        text,
        "the mover Job for restore app no longer exists (finished Jobs are \
             garbage-collected). Showing the log tail saved in status:\n\
             === claim cache ===\n(no logTail recorded for this claim)\n\
             === claim data ===\n--- log tail ---\ndata: restored 12 files\n\
             === claim logs ===\nfailure (PermissionDenied): cannot write /data\n\
             --- kopia stderr tail ---\nERROR permission denied\n\
             --- log tail ---\nlogs: restore failed\n"
    );

    // A direct restore: the top-level pair, unscoped.
    let direct: kopiur_api::RestoreStatus = serde_json::from_value(serde_json::json!({
        "phase": "Failed", "logTail": "direct tail"
    }))
    .unwrap();
    let tails = restore_recorded_tails(Some(&direct));
    assert_eq!(tails.len(), 1);
    assert_eq!(tails[0].scope, None);
    assert_eq!(tails[0].log_tail.as_deref(), Some("direct tail"));
    // No status at all: one empty top-level entry ⇒ the honest note.
    assert!(
        gone_fallback("restore", "r", &restore_recorded_tails(None))
            .contains("no logTail recorded")
    );
}

/// X-6 / OPS-3: `logs -f` stops on `Deleting` (deletes run in batched
/// `snapdel-*` Jobs, so no per-Snapshot mover pod can appear); every other
/// phase — `Unknown` included — is the api's `is_terminal`.
#[test]
fn logs_treats_deleting_as_terminal_no_mover_pods() {
    use kopiur_api::SnapshotPhase;
    use kopiur_api::common::PhaseLabel as _;
    let snap = |phase: Option<&SnapshotPhase>| -> Snapshot {
        let mut v = serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Snapshot",
            "metadata": { "name": "s", "namespace": "billing" },
            "spec": { "policyRef": { "name": "nightly" } },
        });
        if let Some(p) = phase {
            v["status"] = serde_json::json!({ "phase": p.label() });
        }
        serde_json::from_value(v).unwrap()
    };
    assert!(snapshot_terminal(&snap(Some(&SnapshotPhase::Deleting))));
    assert!(!snapshot_terminal(&snap(Some(&SnapshotPhase::Unknown(
        "Quiescing".into()
    )))));
    assert!(!snapshot_terminal(&snap(None)));
    for p in SnapshotPhase::ALL {
        let expected = match p {
            SnapshotPhase::Deleting => true,
            other => other.is_terminal(),
        };
        assert_eq!(snapshot_terminal(&snap(Some(p))), expected, "{p:?}");
    }
}

/// `restore_terminal` is the api's `RestorePhase::is_terminal`; no status is
/// not terminal.
#[test]
fn restore_terminal_matches_api_is_terminal() {
    use kopiur_api::RestorePhase;
    use kopiur_api::common::PhaseLabel as _;
    let restore = |phase: Option<&str>| -> Restore {
        let mut v = serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Restore",
            "metadata": { "name": "r", "namespace": "billing" },
            "spec": {
                "source": { "snapshotRef": { "name": "nightly" } },
                "target": { "pvcRef": { "name": "existing" } },
            },
        });
        if let Some(p) = phase {
            v["status"] = serde_json::json!({ "phase": p });
        }
        serde_json::from_value(v).unwrap()
    };
    assert!(!restore_terminal(&restore(None)));
    assert!(!restore_terminal(&restore(Some("Staging"))));
    for p in RestorePhase::ALL {
        assert_eq!(
            restore_terminal(&restore(Some(p.label()))),
            p.is_terminal(),
            "{p:?}"
        );
    }
}
