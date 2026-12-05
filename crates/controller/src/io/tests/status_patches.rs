use super::*;

// --- idempotent status writes (the hot-loop fix) -------------------------

#[test]
fn status_patch_noop_when_subset_unchanged() {
    let current = serde_json::json!({
        "phase": "Failed",
        "backend": "Filesystem",
        "observedGeneration": 3,
        "conditions": [{ "type": "Bootstrapped", "status": "False", "reason": "PermissionDenied" }],
        "uniqueId": "abc",            // an extra key the desired doesn't touch
    });
    // Desired is a subset that matches → no-op (a merge patch never removes the
    // keys it omits, so we only compare the keys we'd write).
    let desired = serde_json::json!({
        "phase": "Failed",
        "backend": "Filesystem",
        "observedGeneration": 3,
        "conditions": [{ "type": "Bootstrapped", "status": "False", "reason": "PermissionDenied" }],
    });
    assert!(status_patch_is_noop(Some(&current), &desired));
}

#[test]
fn status_patch_not_noop_on_reason_or_generation_or_absent() {
    let current = serde_json::json!({
        "phase": "Failed",
        "observedGeneration": 3,
        "conditions": [{ "type": "Bootstrapped", "status": "False", "reason": "PermissionDenied" }],
    });
    // A new generation must write (the spec changed → re-attempt).
    let newer_gen = serde_json::json!({ "phase": "Failed", "observedGeneration": 4 });
    assert!(!status_patch_is_noop(Some(&current), &newer_gen));
    // A different condition reason must write.
    let new_reason = serde_json::json!({
        "conditions": [{ "type": "Bootstrapped", "status": "False", "reason": "AuthFailure" }],
    });
    assert!(!status_patch_is_noop(Some(&current), &new_reason));
    // No status at all (first reconcile) is never a no-op.
    assert!(!status_patch_is_noop(None, &newer_gen));
    assert!(!status_patch_is_noop(
        Some(&serde_json::Value::Null),
        &newer_gen
    ));
}

#[test]
fn status_patch_noop_ignores_volatile_message_only_when_message_matches() {
    // The condition message is now class-derived (stable). If two desired
    // payloads carry the SAME stable message + same reason/generation, the
    // second is a no-op. (A volatile message would differ here and force a
    // write — which is exactly the loop we removed by switching to summary().)
    let stable = "repository path is not writable by the operator's UID";
    let current = serde_json::json!({
        "phase": "Failed",
        "observedGeneration": 2,
        "conditions": [{ "type": "Bootstrapped", "status": "False", "reason": "PermissionDenied", "message": stable }],
    });
    let desired = serde_json::json!({
        "phase": "Failed",
        "observedGeneration": 2,
        "conditions": [{ "type": "Bootstrapped", "status": "False", "reason": "PermissionDenied", "message": stable }],
    });
    assert!(status_patch_is_noop(Some(&current), &desired));
}

/// The stored status a replication has after a run that finished: the previous
/// request, terminal, with its completion stamp.
fn finished_manual_run() -> serde_json::Value {
    serde_json::json!({
        "manualRun": {
            "requestedAt": "2026-06-11T12:00:00Z",
            "phase": "Succeeded",
            "completedAt": "2026-06-11T12:01:42Z",
        },
    })
}

/// The `desired` payload `patch_manual_run` builds for a FOLLOW-UP request that
/// has not started — built from the typed struct exactly as the controllers do.
fn pending_manual_run_patch() -> serde_json::Value {
    let manual = kopiur_api::common::ReplicationManualRunStatus {
        requested_at: Some("2026-06-11T13:00:00Z".into()),
        phase: Some(kopiur_api::common::ReplicationManualRunPhase::Pending),
        completed_at: None,
    };
    serde_json::json!({ "manualRun": manual })
}

#[test]
fn non_terminal_manual_run_patch_carries_an_explicit_null_completed_at() {
    // #394, the fix itself at the layer that consumes it: `Value::Index` maps a
    // MISSING key to `Null`, so this has to ask for the key with `.get()` —
    // present-and-null is the whole point, and absent is the bug.
    let desired = pending_manual_run_patch();
    assert_eq!(
        desired["manualRun"].get("completedAt"),
        Some(&serde_json::Value::Null),
        "a non-terminal manualRun must NAME completedAt so the merge-patch \
         clears the previous run's stamp; got {desired}"
    );
}

#[test]
fn manual_run_patch_converges_after_clearing_a_stale_completed_at() {
    // The #394 trap is a LOOP, not one pass, so this replays one: patch, let the
    // apiserver apply RFC-7386, rebuild `current` the way the replication
    // controllers do (re-serialize the TYPED status off the refreshed object),
    // and demand the second pass write nothing.
    //
    // Without the explicit null, `desired` simply omits `completedAt`; a merge
    // patch never removes what it omits, so the stale stamp SURVIVES, the
    // rebuilt `current` still differs from `desired`, and every queued pass
    // re-fires a PATCH the apiserver no-ops — forever.
    let desired = pending_manual_run_patch();
    let mut stored = finished_manual_run();
    assert!(
        !status_patch_is_noop(Some(&stored), &desired),
        "answering a NEW request must write"
    );

    // The apiserver applies the merge patch (this is `Patch::Merge`). Given the
    // explicit null it either DELETES the key — plain RFC-7386, what
    // `json_patch::merge` models — or STORES the null verbatim; a nullable CRD
    // field on k8s 1.33 was observed doing the latter. Both outcomes are
    // replayed below, because the guard has to converge under either.
    json_patch::merge(&mut stored, &desired);
    assert!(
        stored["manualRun"].get("completedAt").is_none(),
        "the merge-patch must have cleared the stale stamp; got {stored}"
    );

    // Next reconcile: `current` is the typed status of the refreshed object,
    // re-serialized — the exact round trip `patch_manual_run` performs.
    let converges = |stored: &serde_json::Value| {
        let typed: kopiur_api::common::ReplicationManualRunStatus =
            serde_json::from_value(stored["manualRun"].clone()).expect("stored manualRun decodes");
        let current = serde_json::json!({ "manualRun": typed });
        assert!(
            status_patch_is_noop(Some(&current), &desired),
            "the guard must CONVERGE once the stamp is cleared; current {current}, \
             desired {desired}"
        );
    };
    converges(&stored);

    // The other apiserver outcome: the null is STORED rather than deleted. It
    // decodes to `None` just the same (`#[serde(default)]` on an `Option`), so
    // the rebuilt `current` is identical and the guard converges here too.
    let stored_null = serde_json::json!({
        "manualRun": {
            "requestedAt": "2026-06-11T13:00:00Z",
            "phase": "Pending",
            "completedAt": null,
        },
    });
    converges(&stored_null);
}

#[test]
fn terminal_gate_only_on_failed_at_current_generation() {
    use kopiur_api::RepositoryPhase;
    // Failed at the current generation → terminal (hard-stop).
    assert!(is_terminal_for_generation(
        Some(&RepositoryPhase::Failed),
        Some(5),
        Some(5)
    ));
    // Failed but the spec moved on (gen bumped) → gate reopens, re-attempt.
    assert!(!is_terminal_for_generation(
        Some(&RepositoryPhase::Failed),
        Some(5),
        Some(6)
    ));
    // Degraded (a retryable failure) is never terminal — keep retrying.
    assert!(!is_terminal_for_generation(
        Some(&RepositoryPhase::Degraded),
        Some(5),
        Some(5)
    ));
    // No generation yet / no observed generation → not terminal.
    assert!(!is_terminal_for_generation(
        Some(&RepositoryPhase::Failed),
        None,
        Some(5)
    ));
    assert!(!is_terminal_for_generation(
        Some(&RepositoryPhase::Failed),
        Some(5),
        None
    ));
    // A phase written by a NEWER operator is never a hard stop: parking someone
    // else's repository forever on an unreadable phase is worse than one extra
    // idempotent connect attempt.
    assert!(!is_terminal_for_generation(
        Some(&RepositoryPhase::Unknown("Upgrading".into())),
        Some(5),
        Some(5)
    ));
}

#[test]
fn terminal_gate_reopens_when_credential_secret_changes() {
    use kopiur_api::RepositoryPhase;
    // Terminally Failed at gen 5; the password Secret recorded at failure was rv "100".
    let failed = |recorded: Option<&str>, current: &str| {
        terminal_gate_holds(
            Some(&RepositoryPhase::Failed),
            Some(5),
            Some(5),
            recorded,
            current,
            false,
            false,
        )
    };
    // Same Secret revision → gate HOLDS (quiet heartbeat, don't re-hit the backend).
    assert!(failed(Some("100"), "100"));
    // The Secret's content was edited (rv bumped) → gate REOPENS even though the
    // generation is unchanged. This is the regression fix: a fixed password Secret
    // re-triggers a connect instead of parking the repo as Failed forever.
    assert!(!failed(Some("100"), "200"));
    // First failure recorded no version (older status / upgrade) → reopen, re-attempt.
    assert!(!failed(None, "100"));
    // A non-terminal phase never holds, regardless of the version match.
    assert!(!terminal_gate_holds(
        Some(&RepositoryPhase::Degraded),
        Some(5),
        Some(5),
        Some("100"),
        "100",
        false,
        false
    ));
    // A spec change (gen bumped) reopens regardless of the version match.
    assert!(!terminal_gate_holds(
        Some(&RepositoryPhase::Failed),
        Some(5),
        Some(6),
        Some("100"),
        "100",
        false,
        false
    ));
    // #435: a live valid `allow-reinitialize` ack is the THIRD opener. Nothing
    // else changed — same generation, same Secret revision, still terminally
    // Failed — but the human asked for a deliberate re-initialize, and an
    // annotation edit bumps neither of the other two inputs.
    assert!(!terminal_gate_holds(
        Some(&RepositoryPhase::Failed),
        Some(5),
        Some(5),
        Some("100"),
        "100",
        true,
        false
    ));
    // #830: a fresh reverify token on the terminal repository is the FOURTH
    // opener — the human's retry for a failure no spec/credential edit changes.
    assert!(!terminal_gate_holds(
        Some(&RepositoryPhase::Failed),
        Some(5),
        Some(5),
        Some("100"),
        "100",
        false,
        true
    ));
}
