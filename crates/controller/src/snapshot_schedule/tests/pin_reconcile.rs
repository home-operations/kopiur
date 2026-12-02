use super::*;

/// Drive `reconcile_inner` for a schedule whose `nextSchedule` is pinned in the
/// FUTURE (so the not-due `Wait` arm is taken and the only status write, if any,
/// is the pin recompute) against a repository advertising `schedule_defaults`.
/// Returns the `nextSchedule` object of the status patch, if one was written.
async fn reconcile_with_repo_defaults(
    schedule: SnapshotSchedule,
    schedule_defaults: serde_json::Value,
) -> Option<serde_json::Value> {
    reconcile_logged(schedule, schedule_defaults)
        .await
        .iter()
        .find(|(line, _)| line.contains("/snapshotschedules/nightly/status"))
        .and_then(|(_, body)| body.pointer("/status/nextSchedule").cloned())
}

/// [`reconcile_with_repo_defaults`], but returning every request it made
/// (method + path, and body), so a test can assert what was NOT written too.
async fn reconcile_logged(
    schedule: SnapshotSchedule,
    schedule_defaults: serde_json::Value,
) -> Vec<(String, serde_json::Value)> {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = body_recording_client(log.clone(), move |_method, path| {
        if path.contains("/snapshotpolicies/") {
            return (StatusCode::OK, policy_body("apps", "pg"));
        }
        if path.contains("/repositories/") {
            return (
                StatusCode::OK,
                repository_body("apps", "repo", schedule_defaults.clone()),
            );
        }
        if path.contains("/snapshotschedules/") {
            return (StatusCode::OK, schedule_body("apps", "nightly"));
        }
        (StatusCode::OK, ok_status())
    });
    let ctx = Context::test_context(client);
    // An empty, synced Snapshot store: no children, so no active run.
    prime_snapshot_store(&ctx, vec![], true);
    reconcile_inner(&schedule, &ctx)
        .await
        .expect("reconcile must succeed");
    log.lock().unwrap().clone()
}

/// **The pin-invalidation deliverable, end to end.** A schedule pinned with a
/// `10m` window whose repository now advertises `scheduleDefaults.jitter: 30m`
/// must recompute its pinned slot THIS reconcile and re-pin the NEW window —
/// not take the change an arbitrary slot later.
#[tokio::test]
async fn a_changed_repo_default_jitter_re_pins_next_schedule_with_the_new_window() {
    let pin = reconcile_with_repo_defaults(
        inheriting_pinned_schedule(Some("10m")),
        serde_json::json!({ "jitter": "30m" }),
    )
    .await
    .expect("the stale pin must be recomputed, which writes status");
    assert_eq!(
        pin["jitter"], "30m",
        "the re-pin must record the NEWLY inherited window"
    );
    assert_eq!(pin["timezone"], "UTC");
    assert!(
        pin["at"].as_str().is_some(),
        "a recomputed slot must be pinned"
    );
}

/// **The upgrade-churn rule, end to end.** A pre-upgrade pin records no jitter.
/// An inherited window must NOT retroactively invalidate it — otherwise every
/// pinned schedule in the cluster recomputes on the operator upgrade. The
/// not-due arm writes no `nextSchedule` at all.
#[tokio::test]
async fn an_absent_pinned_jitter_does_not_churn_on_upgrade() {
    let pin = reconcile_with_repo_defaults(
        inheriting_pinned_schedule(None),
        serde_json::json!({ "jitter": "30m" }),
    )
    .await;
    assert!(
        pin.is_none(),
        "a legacy pin with no recorded window must not be recomputed, got {pin:?}"
    );
}

/// **Byte-identical regression, end to end.** A repository setting ONLY
/// `scheduleDefaults.timezone` — the pre-jitter world — must leave an
/// established pin completely untouched.
#[tokio::test]
async fn a_timezone_only_repo_default_leaves_an_established_pin_untouched() {
    let pin = reconcile_with_repo_defaults(
        inheriting_pinned_schedule(None),
        serde_json::json!({ "timezone": "UTC" }),
    )
    .await;
    assert!(
        pin.is_none(),
        "a timezone-only default must not rewrite the pin, got {pin:?}"
    );
}

/// The steady state after inheritance has landed: pinned window == inherited
/// window ⇒ no recompute, no status churn on every reconcile.
#[tokio::test]
async fn an_unchanged_inherited_jitter_window_is_patch_free() {
    let requests = reconcile_logged(
        inheriting_pinned_schedule(Some("30m")),
        serde_json::json!({ "jitter": "30m" }),
    )
    .await;
    let patch = status_patch(&requests);
    assert!(
        patch.is_none(),
        "the steady state must not write status at all, got {patch:?}"
    );
}

// --- #545: a cron edit must invalidate the pin --------------------------

#[test]
fn the_wait_path_patches_only_on_a_change_or_a_stale_generation() {
    let mut s = inheriting_pinned_schedule(None);
    let resolved = resolved("UTC");
    let steady = WaitFacts::default();
    assert!(
        !wait_needs_status_patch(&s, &resolved, steady),
        "steady state is patch-free"
    );
    // A spec edit bumped the generation: catch up.
    s.metadata.generation = Some(4);
    assert!(wait_needs_status_patch(&s, &resolved, steady));
    // A degraded pass never writes, even with a stale generation.
    assert!(!wait_needs_status_patch(&s, &degraded_inherited(), steady));
    // A missing status is stale too (generation absent counts as 0).
    s.status = None;
    s.metadata.generation = None;
    assert!(wait_needs_status_patch(&s, &resolved, steady));
    // A condition change alone still patches.
    let s = inheriting_pinned_schedule(None);
    assert!(wait_needs_status_patch(
        &s,
        &resolved,
        WaitFacts {
            tz_ambiguous: true,
            ..steady
        }
    ));
    assert!(wait_needs_status_patch(
        &s,
        &resolved,
        WaitFacts {
            parked: true,
            ..steady
        }
    ));
}

/// **#545, end to end.** The pin was computed from `0 3 * * *` and is DUE;
/// the user has since edited the cron to `0 4 * * *`. The old slot must not
/// fire: the reconcile re-pins from the new expression (recording it) and
/// mints no Snapshot. Pre-fix the stale slot fired one more time.
#[tokio::test]
async fn a_cron_edit_re_pins_next_schedule_without_firing_the_old_slot() {
    let mut schedule = inheriting_pinned_schedule(None);
    schedule.spec.schedule.cron = "0 4 * * *".into();
    schedule.metadata.generation = Some(4);
    let pin = schedule
        .status
        .as_mut()
        .and_then(|s| s.next_schedule.as_mut())
        .unwrap();
    pin.at = Some((Utc::now() - chrono::Duration::minutes(5)).to_rfc3339());
    pin.cron = Some("0 3 * * *".into());

    let requests = reconcile_logged(schedule, serde_json::json!({})).await;
    let joined: Vec<&str> = requests.iter().map(|(l, _)| l.as_str()).collect();
    assert!(
        !requests
            .iter()
            .any(|(l, _)| l.starts_with("PATCH ") && l.contains("/snapshots/")),
        "the stale slot of the OLD cron must not fire: {joined:?}"
    );
    let status = status_patch(&requests).expect("the stale pin must be recomputed");
    assert_eq!(status["nextSchedule"]["cron"], "0 4 * * *");
    let at = status["nextSchedule"]["at"].as_str().expect("a new slot");
    let at = DateTime::parse_from_rfc3339(at).unwrap();
    assert_eq!(
        at.format("%H:%M").to_string(),
        "04:00",
        "the new slot comes from the NEW expression"
    );
    assert_eq!(status["observedGeneration"], 4);
}

/// A legacy pin (no recorded cron) under a changed spec cron is left alone,
/// through the real reconcile: the not-due path must not re-pin it.
#[tokio::test]
async fn a_legacy_pin_with_no_recorded_cron_is_not_re_pinned() {
    let mut schedule = inheriting_pinned_schedule(None);
    schedule.spec.schedule.cron = "0 4 * * *".into();
    let requests = reconcile_logged(schedule, serde_json::json!({})).await;
    assert!(
        status_patch(&requests).is_none(),
        "an absent recorded cron is 'unchanged' (pruned-field safety)"
    );
}

/// **#545, second half.** Any spec edit bumps `metadata.generation`; the
/// not-due path must catch `status.observedGeneration` (and Ready's) up, or a
/// `suspend: true` toggle keeps reporting `Ready=True/Scheduled` until the
/// next fire. Pre-fix the not-due path wrote nothing here.
#[tokio::test]
async fn a_spec_edit_catches_observed_generation_up_on_the_wait_path() {
    let mut schedule = inheriting_pinned_schedule(None);
    schedule.metadata.generation = Some(4);
    schedule.spec.schedule.suspend = true;
    let requests = reconcile_logged(schedule, serde_json::json!({})).await;
    let status = status_patch(&requests).expect("a stale observedGeneration must be patched");
    assert_eq!(status["observedGeneration"], 4);
    assert!(
        status.get("nextSchedule").is_none(),
        "catching the generation up must not move the pin: {status}"
    );
    let ready = status["conditions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["type"] == "Ready")
        .expect("Ready condition");
    assert_eq!(ready["reason"], "Suspended");
    assert_eq!(ready["observedGeneration"], 4);
}

/// A repository GET failure (`Degraded`) must keep BOTH pinned timing inputs —
/// the transient-blip invariant, driven through the real reconcile rather than
/// only the pure kernel.
#[tokio::test]
async fn a_repository_read_failure_leaves_the_pin_untouched() {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = body_recording_client(log.clone(), |_method, path| {
        if path.contains("/snapshotpolicies/") {
            return (StatusCode::OK, policy_body("apps", "pg"));
        }
        if path.contains("/repositories/") {
            // The apiserver blip: the referent cannot be read this pass.
            return (StatusCode::INTERNAL_SERVER_ERROR, ok_status());
        }
        if path.contains("/snapshotschedules/") {
            return (StatusCode::OK, schedule_body("apps", "nightly"));
        }
        (StatusCode::OK, ok_status())
    });
    let ctx = Context::test_context(client);
    prime_snapshot_store(&ctx, vec![], true);
    // Pinned with a 10m window; a Degraded pass must not touch it even though
    // "resolution failed" would otherwise look like "no jitter".
    let schedule = inheriting_pinned_schedule(Some("10m"));
    reconcile_inner(&schedule, &ctx)
        .await
        .expect("a degraded pass must not fail the reconcile");
    let requests = log.lock().unwrap().clone();
    let repinned = requests
        .iter()
        .find(|(line, _)| line.contains("/snapshotschedules/nightly/status"))
        .and_then(|(_, body)| body.pointer("/status/nextSchedule").cloned());
    assert!(
        repinned.is_none(),
        "a transient referent failure must never move an established pin, got {repinned:?}"
    );
}
