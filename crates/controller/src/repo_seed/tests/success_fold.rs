use super::*;

#[test]
fn the_success_fold_distinguishes_a_real_seed_from_the_standing_no_op() {
    let now = "2026-08-17T03:00:00+00:00";
    // A real MIGRATE copy: seededAt + both counts + the Seeded reason, and
    // an Event that warns about adoption-time pruning.
    let performed = SeedOutcome::performed(
        SeedModeSpec::Migrate,
        "Repository/offsite".into(),
        412,
        Some(412),
    );
    let fold = seed_success_fold(&performed, None, now);
    assert_eq!(fold.reason, kopiur_api::consts::SEEDED_REASON);
    assert_eq!(fold.outcome, crate::metrics::SeedOutcomeLabel::Seeded);
    assert_eq!(fold.status["seed"]["seededAt"], serde_json::json!(now));
    assert_eq!(fold.status["seed"]["mode"], serde_json::json!("migrate"));
    assert_eq!(fold.status["seed"]["snapshotCount"], serde_json::json!(412));
    assert_eq!(
        fold.status["seed"]["snapshotsCopied"],
        serde_json::json!(412)
    );
    let event = fold.event.expect("a real seed announces itself");
    assert!(event.contains("retention"), "{event}");
    assert!(event.contains("SnapshotPolic"), "{event}");

    // A BLOB copy leaves `snapshotsCopied` unset — it moves storage, not
    // manifests — and the post-seed catalog listing reports the count on
    // storageStats instead.
    let blob = SeedOutcome::performed(SeedModeSpec::Blob, "S3".into(), 7, None);
    let fold = seed_success_fold(&blob, None, now);
    assert_eq!(fold.status["seed"]["snapshotCount"], serde_json::json!(7));
    assert!(fold.status["seed"].get("snapshotsCopied").is_none());

    // The STANDING NO-OP: no seededAt, no counts (nothing was opened, so
    // reporting 0 would be a lie), its own reason and metric label, and NO
    // Event — nothing happened.
    let noop = SeedOutcome::already_initialized(SeedModeSpec::Blob, "S3".into());
    let fold = seed_success_fold(&noop, None, now);
    assert_eq!(fold.reason, kopiur_api::consts::ALREADY_INITIALIZED_REASON);
    assert_eq!(
        fold.outcome,
        crate::metrics::SeedOutcomeLabel::AlreadyInitialized
    );
    assert!(fold.status["seed"].get("seededAt").is_none());
    assert!(fold.status["seed"].get("snapshotCount").is_none());
    assert!(fold.event.is_none());
}

/// HOT-LOOP REGRESSION (#396 follow-up). `finalize_bootstrap` re-enters on
/// every reconcile while the finished bootstrap Job lingers and re-folds the
/// SAME `SeedOutcome` out of the same result ConfigMap. That steady-state
/// pass must be a no-op under `io::status_patch_is_noop`, or the write bumps
/// `resourceVersion`, the primary watch re-delivers the object and the
/// repository spins until the Job's TTL.
///
/// Shaped like the e2e's `e2e-seed-mig-dst`: a completed MIGRATE seed on a
/// `Ready` repository. Both failure modes are covered — the wall clock
/// advancing between passes, and the marker (`startedAt`) the stored
/// sub-object carries but the fold used to omit.
#[test]
fn re_folding_a_finished_seed_is_a_byte_stable_no_op() {
    use kopiur_api::repository::RepositoryStatus;

    let outcome = SeedOutcome::performed(
        SeedModeSpec::Migrate,
        "Repository/e2e-seed-mig-src".into(),
        1,
        Some(1),
    );
    // The marker stamped by `seed_marker_patch` before the seeding Job ran.
    let marker = SeedStatus {
        started_at: Some("2026-08-26T03:33:20+00:00".into()),
        ..Default::default()
    };

    // FIRST fold: nothing recorded yet, so `now` is what gets stamped.
    let first = seed_success_fold(&outcome, Some(&marker), "2026-08-26T03:33:26+00:00");
    assert_eq!(
        first.status["seed"]["seededAt"],
        serde_json::json!("2026-08-26T03:33:26+00:00"),
        "the first fold stamps the completion time"
    );
    assert_eq!(
        first.status["seed"]["startedAt"],
        serde_json::json!("2026-08-26T03:33:20+00:00"),
        "the seed-attempt marker rides the patch, or the no-op compare below \
             can never hold"
    );

    // What that first pass persisted, read back the way the reconciler reads
    // it (`serde_json::to_value(&repo.status)`).
    let stored = RepositoryStatus {
        phase: Some(kopiur_api::RepositoryPhase::Ready),
        observed_generation: Some(1),
        unique_id: Some("c36584a9".into()),
        backend: Some("Filesystem".into()),
        seed: Some(SeedStatus {
            started_at: marker.started_at.clone(),
            seeded_at: Some("2026-08-26T03:33:26+00:00".into()),
            mode: Some(SeedMode::Migrate),
            source: Some("Repository/e2e-seed-mig-src".into()),
            snapshot_count: Some(1),
            snapshots_copied: Some(1),
            damaged_copies: None,
        }),
        ..Default::default()
    };
    let current = serde_json::to_value(Some(&stored)).expect("status serializes");
    let existing = stored.seed.as_ref();

    // EVERY later pass, minutes later on the wall clock, is a no-op.
    let mut later = serde_json::json!({
        "phase": "Ready",
        "backend": "Filesystem",
        "uniqueId": "c36584a9",
        "observedGeneration": 1,
    });
    merge_seed_status(
        &mut later,
        &seed_success_fold(&outcome, existing, "2026-08-26T03:51:54+00:00").status,
    );
    assert!(
        io::status_patch_is_noop(Some(&current), &later),
        "the steady-state re-fold must not re-write status (hot loop): {later}"
    );

    // The standing no-op arm carries the marker forward too, so an
    // `AlreadyInitialized` repository is equally quiet.
    let adopted = SeedOutcome::already_initialized(SeedModeSpec::Blob, "S3".into());
    let fold = seed_success_fold(&adopted, Some(&marker), "2026-08-26T03:51:54+00:00");
    assert_eq!(
        fold.status["seed"]["startedAt"],
        serde_json::json!("2026-08-26T03:33:20+00:00")
    );
    assert!(fold.status["seed"].get("seededAt").is_none());
}

#[test]
fn merging_the_seed_fold_never_drops_a_key_already_in_the_patch() {
    // `status_patch` is assembled key-by-key before ONE patch, so a plain
    // assignment would drop whatever `seed` already held.
    let mut patch = serde_json::json!({
        "phase": "Ready",
        "seed": { "startedAt": "2026-08-17T00:00:00Z" },
    });
    let fold = seed_success_fold(
        &SeedOutcome::performed(SeedModeSpec::Blob, "S3".into(), 3, None),
        None,
        "2026-08-17T03:00:00Z",
    );
    merge_seed_status(&mut patch, &fold.status);
    assert_eq!(
        patch["seed"]["startedAt"],
        serde_json::json!("2026-08-17T00:00:00Z"),
        "the marker survives the success fold"
    );
    assert_eq!(
        patch["seed"]["seededAt"],
        serde_json::json!("2026-08-17T03:00:00Z")
    );
    assert_eq!(patch["phase"], serde_json::json!("Ready"));

    // No prior `seed` key: the fold lands whole.
    let mut patch = serde_json::json!({ "phase": "Ready" });
    merge_seed_status(&mut patch, &fold.status);
    assert_eq!(patch["seed"]["mode"], serde_json::json!("blob"));

    // A fold with no `seed` key is inert (defensive: the helper is the only
    // writer of this sub-object).
    let mut patch = serde_json::json!({ "phase": "Ready" });
    merge_seed_status(&mut patch, &serde_json::json!({}));
    assert!(patch.get("seed").is_none());
}

/// kopia saves a copy it could not read completely and exits 0. After a recovery
/// that has to be on the repository, not only in the log of a Job that is gone.
#[test]
fn a_seed_with_damaged_copies_says_so() {
    let outcome = |damaged| {
        SeedOutcome::performed(SeedModeSpec::Migrate, "Repository/a".into(), 5, Some(5))
            .with_damaged_copies(damaged)
    };
    let fold = seed_success_fold(&outcome(2), None, "2026-01-01T00:00:00Z");
    assert_eq!(fold.status["seed"]["damagedCopies"], 2);
    assert!(
        fold.message.contains("2 of them lack files"),
        "{}",
        fold.message
    );
    let healthy = seed_success_fold(&outcome(0), None, "2026-01-01T00:00:00Z");
    assert!(healthy.status["seed"].get("damagedCopies").is_none());
    assert!(!healthy.message.contains("lack files"));
}
