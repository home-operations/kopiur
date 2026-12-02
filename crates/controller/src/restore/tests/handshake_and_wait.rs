use super::*;

// --- #233: the populator handshake verdict --------------------------------
// The bug: a `Restore` re-created (GitOps prune + re-apply) over a claim that is
// ALREADY bound used to provision a prime PVC and run a full restore into it, then
// park forever — the prime could never be adopted (a CSI populator only hands volumes
// to UNBOUND claims), so it sat `Bound` holding a complete copy of the data. Every
// binding ordering is decided here, exhaustively, in one pure place.

#[test]
fn populator_handshake_covers_every_binding_ordering() {
    let unbound = pvc(serde_json::json!({ "metadata": { "name": "c" }, "spec": {} }));
    let bound_ours = pvc(serde_json::json!({
        "metadata": { "name": "c" }, "spec": { "volumeName": "pv-ours" },
    }));
    let bound_foreign = pvc(serde_json::json!({
        "metadata": { "name": "c" }, "spec": { "volumeName": "pv-theirs" },
    }));
    // Bound only through `status.phase` — `spec.volumeName` not observed yet.
    let bound_by_phase = pvc(serde_json::json!({
        "metadata": { "name": "c" }, "spec": {}, "status": { "phase": "Bound" },
    }));

    // No rebind of ours + unbound claim → the normal populate path (also the WFFC
    // shape before a pod schedules the claim).
    assert_eq!(
        populator_handshake(&unbound, None),
        PopulatorHandshake::Populate
    );

    // THE #233 CASE: no rebind of ours + an already-bound claim → nothing to populate.
    assert_eq!(
        populator_handshake(&bound_foreign, None),
        PopulatorHandshake::NothingToPopulate
    );
    // …including a claim that only reads bound through its phase.
    assert_eq!(
        populator_handshake(&bound_by_phase, None),
        PopulatorHandshake::NothingToPopulate
    );

    // Mid-handover: our rebind is issued but the claim has not bound yet. This is the
    // guard that must NOT misfire — reaping here would kill a healthy restore.
    assert_eq!(
        populator_handshake(&unbound, Some("pv-ours")),
        PopulatorHandshake::AwaitingBind
    );
    // Bound-by-phase-only WITH our rebind outstanding is still mid-handover, NOT a lost
    // rebind: `spec.volumeName` is the only field that says WHICH volume won the claim.
    assert_eq!(
        populator_handshake(&bound_by_phase, Some("pv-ours")),
        PopulatorHandshake::AwaitingBind
    );

    // The handover landed → finalize (restore the PV's reclaim policy, GC the prime).
    assert_eq!(
        populator_handshake(&bound_ours, Some("pv-ours")),
        PopulatorHandshake::FinalizeRebound {
            pv: "pv-ours".into()
        }
    );

    // Our rebind was issued but a DIFFERENT PV won the claim: the handover is lost and
    // can never complete. Reap — and keep our PV, which holds the restored data.
    assert_eq!(
        populator_handshake(&bound_foreign, Some("pv-ours")),
        PopulatorHandshake::LostRebind {
            pv: "pv-ours".into()
        }
    );
}

/// The no-op and reap messages are what a human reads when 49 prime PVCs vanish, so the
/// what/why/fix text is asserted like any other behavior.
#[test]
fn target_already_bound_messages_say_what_why_fix() {
    let msg = target_already_bound_message("plex-config", Some("pvc-abc"));
    assert!(msg.contains("`plex-config`"), "{msg}");
    assert!(msg.contains("already bound"), "{msg}");
    assert!(msg.contains("PersistentVolume `pvc-abc`"), "{msg}");
    // The fix: re-create the CLAIM (deleting the Restore just re-triggers this no-op).
    assert!(msg.contains("delete the PVC"), "{msg}");
    // Say plainly that no restore ran.
    assert!(msg.contains("no restore ran"), "{msg}");
    // A claim bound without an observed volumeName still reads sensibly.
    assert!(
        target_already_bound_message("plex-config", None).contains("a PersistentVolume"),
        "unnamed volume must not render as an empty backtick pair"
    );

    let note =
        reaped_populate_artifacts_note(&["prime PVC `prime-9f2`".to_string()], "plex-config", None);
    assert!(note.contains("prime PVC `prime-9f2`"), "{note}");
    assert!(note.contains("plex-config"), "{note}");
    // A lost rebind must say the volume was KEPT — the data is in there.
    let kept = reaped_populate_artifacts_note(
        &["populate Job `plex-populate`".to_string()],
        "plex-config",
        Some("pv-xyz"),
    );
    assert!(kept.contains("pv-xyz"), "{kept}");
    assert!(kept.contains("Retain"), "{kept}");
    assert!(kept.contains("kept"), "{kept}");
}

/// A LOST rebind is not an already-bound no-op: a prime WAS provisioned, a restore DID run,
/// and a full-size volume is now `Retain`ed. Telling the operator "nothing was provisioned,
/// no restore ran" there would hide storage they have just become responsible for.
#[test]
fn lost_rebind_message_never_claims_nothing_ran() {
    let msg = lost_rebind_message("plex-config", "pv-ours");
    assert!(msg.contains("`plex-config`"), "{msg}");
    assert!(msg.contains("pv-ours"), "{msg}");
    assert!(msg.contains("Retain"), "{msg}");
    assert!(
        !msg.contains("no restore ran"),
        "a lost rebind DID run a restore: {msg}"
    );
    assert!(
        msg.contains("restored data is not in the claim"),
        "must say where the data actually is: {msg}"
    );
}

/// A claim bound out from under a RUNNING populate is a hijacked handover, not a success:
/// the app is about to start on someone else's (probably empty) volume, so reporting
/// `Ready=True` would tell `kubectl wait`/Flux a restore landed when it did not.
#[test]
fn populate_hijacked_message_points_at_the_provisioner() {
    let msg = populate_hijacked_message("plex-config", Some("pv-empty"));
    assert!(msg.contains("`plex-config`"), "{msg}");
    assert!(msg.contains("pv-empty"), "{msg}");
    assert!(msg.contains("AnyVolumeDataSource"), "{msg}");
    assert!(msg.contains("create a new Restore"), "{msg}");
    assert!(
        populate_hijacked_message("plex-config", None).contains("another PersistentVolume"),
        "an unnamed volume must not render as an empty backtick pair"
    );
}

/// The `waitTimeout` window is anchored at `status.waitStartedAt` — the instant the
/// restore could first PROCEED — and falls back to the Restore's creation only while no
/// anchor has been stamped (#380). Precedence matrix: unset, set, stamped-before-creation.
#[test]
fn effective_wait_anchor_prefers_the_stamped_window_start() {
    // 2026-01-01T00:00:00Z == 1767225600. The Restore itself was created long before.
    let created = 1_000_000_000;

    // Unset → the creation timestamp (the pre-#380 behavior, and what a Restore that has
    // not yet cleared the readiness gate still reads).
    assert_eq!(
        effective_wait_anchor(&restore_with_anchor(None), created),
        created
    );

    // Stamped → the stamp wins, so the window measures from when it OPENED.
    assert_eq!(
        effective_wait_anchor(&restore_with_anchor(Some("2026-01-01T00:00:00Z")), created),
        1_767_225_600
    );
    // Non-UTC offsets are honored (RFC3339, not a fixed `Z` shape).
    assert_eq!(
        effective_wait_anchor(
            &restore_with_anchor(Some("2026-01-01T01:00:00+01:00")),
            created
        ),
        1_767_225_600
    );

    // An anchor that predates creation never SHORTENS the window (hand-edited status,
    // clock skew): the change is one-directional — windows only ever extend.
    assert_eq!(
        effective_wait_anchor(&restore_with_anchor(Some("2001-09-09T01:46:40Z")), created),
        created
    );
    // Garbage is inert rather than fatal.
    assert_eq!(
        effective_wait_anchor(&restore_with_anchor(Some("not-a-timestamp")), created),
        created
    );
}

/// The regression this whole change exists for: the mover's absolute wait deadline is
/// `anchor + waitTimeout`, NOT `creation + waitTimeout`. A Restore parked for a week on a
/// not-Ready repository (or a populator with no claim) must still get its full window on
/// the pass that finally opens it — otherwise a `fromPolicy` source, defaulting to
/// `onMissingSnapshot: Continue`, provisions an EMPTY volume instantly.
#[test]
fn wait_deadline_runs_from_the_anchor_not_from_creation() {
    let created = 1_000_000_000; // long ago
    let opened = 1_767_225_600; // 2026-01-01T00:00:00Z — the gate finally cleared
    let restore = restore_with_anchor(Some("2026-01-01T00:00:00Z"));
    let anchor = effective_wait_anchor(&restore, created);

    // The deadline the mover polls against: anchor + 5m.
    assert_eq!(
        wait_deadline_rfc3339(anchor, Some("5m")).as_deref(),
        Some("2026-01-01T00:05:00+00:00")
    );
    // Anchored at creation it would have closed in 2001 — the pre-fix bug.
    assert!(
        wait_deadline_rfc3339(created, Some("5m")).unwrap()
            < wait_deadline_rfc3339(anchor, Some("5m")).unwrap()
    );

    // ...and the controller-side wait agrees: the full 5m remains one second after the
    // window opened, where the creation-anchored window had long since elapsed.
    assert_eq!(
        wait_remaining_secs(anchor, Some("5m"), opened + 60),
        Some(240)
    );
    assert_eq!(wait_remaining_secs(created, Some("5m"), opened + 60), None);

    // No window configured / unparseable ⇒ no deadline at all (unchanged).
    assert_eq!(wait_deadline_rfc3339(anchor, None), None);
    assert_eq!(wait_deadline_rfc3339(anchor, Some("later")), None);
}

#[test]
fn wait_park_report_names_the_blocker_and_picks_the_cadence() {
    let (reason, msg, requeue) = wait_park_report(WaitWindow::Open(1000), Some("5m"), 240);
    assert_eq!(reason, "WaitingForSnapshot");
    assert!(msg.contains("no snapshot matched"), "{msg}");
    assert!(msg.contains("waitTimeout (5m)"), "{msg}");
    assert!(msg.contains("status.waitStartedAt"), "{msg}");
    assert_eq!(requeue, 15, "the wait cadence is capped at 15s");
    // ...but never past the deadline.
    assert_eq!(wait_park_report(WaitWindow::Open(1000), Some("5m"), 3).2, 3);
    assert_eq!(wait_park_report(WaitWindow::Open(1000), Some("5m"), 0).2, 1);

    let (reason, msg, requeue) = wait_park_report(WaitWindow::AwaitingClaim(1000), Some("5m"), 240);
    assert_eq!(reason, "AwaitingPvcDataSourceRef");
    assert!(
        msg.contains("dataSourceRef") && msg.contains("Create the claiming PVC"),
        "the message must name the real blocker and the fix: {msg}"
    );
    assert!(
        msg.contains("has not started"),
        "it must say the window has not started, not imply a snapshot wait: {msg}"
    );
    assert!(
        !msg.contains("no snapshot matched"),
        "an unclaimed populator is not waiting on a snapshot: {msg}"
    );
    assert_eq!(
        requeue, 30,
        "the awaiting-claim cadence, not the wait cadence"
    );

    // Whichever state, the anchor the caller measures with is the one it carries.
    assert_eq!(WaitWindow::Open(1000).anchor(), 1000);
    assert_eq!(WaitWindow::AwaitingClaim(7).anchor(), 7);
}
