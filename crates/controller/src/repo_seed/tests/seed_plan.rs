use super::*;

/// A minimal migrate seed — the mode with no kopia-side no-clobber backstop,
/// so the mode the resume guard actually protects.
fn a_seed() -> SeedSpec {
    seed_spec(serde_json::json!({
        "from": { "repository": { "kind": "Repository", "name": "offsite" } }
    }))
}

/// The marker a bootstrap that STARTED seeding and died leaves behind.
fn interrupted_attempt() -> SeedStatus {
    SeedStatus {
        started_at: Some("2026-01-01T00:00:00Z".into()),
        ..Default::default()
    }
}

/// The brief's case, and review I3: on an acknowledged re-initialize a
/// `startedAt` with no `seededAt` must produce a FRESH seed, never a resume.
///
/// The marker describes an attempt against the repository that has since been
/// wiped. `seed_resume` is deliberately the sole guard on a resuming migrate
/// (there is no kopia-side check — `sync-to`'s format-blob comparison only
/// covers blob mode), so resuming here would re-run `kopia snapshot migrate`
/// into a backend holding nothing the interrupted attempt ever wrote.
#[test]
fn an_acked_reinitialize_seeds_fresh_and_never_resumes_the_old_attempt() {
    let seed = a_seed();
    let marker = interrupted_attempt();

    // WITHOUT the ack this is the ordinary #380 resume: the pin is unset (the
    // repository never finished bootstrapping), so the seed is armed and the
    // marker says continue.
    let ordinary = reinit_seed_plan(Some(&seed), None, Some(&marker), false);
    assert!(ordinary.armed);
    assert!(ordinary.resume, "#380's resume must be untouched");
    assert!(!ordinary.clear_status);

    // WITH the ack — the repository IS pinned (that is what the ack names) —
    // the pass is a first bootstrap by decree: armed despite the pin, and
    // never a resume.
    let acked = reinit_seed_plan(Some(&seed), Some("U1"), Some(&marker), true);
    assert!(
        acked.armed,
        "a configured spec.seed must re-seed the emptied backend, not stay the \
             standing no-op it is on a live repository"
    );
    assert!(
        !acked.resume,
        "the marker describes an attempt against the WIPED repository"
    );
    assert!(
        acked.clear_status,
        "the stale marker must be removed outright, or the fresh one inherits \
             its seededAt/snapshotCount"
    );
}

#[test]
fn reinit_seed_plan_leaves_every_ordinary_pass_exactly_as_it_was() {
    let seed = a_seed();
    let done = SeedStatus {
        started_at: Some("2026-01-01T00:00:00Z".into()),
        seeded_at: Some("2026-01-01T01:00:00Z".into()),
        ..Default::default()
    };

    // A live repository with a standing spec.seed: the documented no-op.
    let live = reinit_seed_plan(Some(&seed), Some("U1"), Some(&done), false);
    assert!(!live.armed);
    assert!(!live.resume);
    assert!(!live.clear_status);

    // No spec.seed at all: nothing is ever armed, ack or not.
    for reinit in [false, true] {
        let none = reinit_seed_plan(None, Some("U1"), Some(&done), reinit);
        assert!(!none.armed);
        assert!(!none.resume);
    }

    // An ack'd pass on a repository that never recorded a seed attempt has
    // nothing to clear (so no pointless status write on the launch path).
    assert!(!reinit_seed_plan(Some(&seed), Some("U1"), None, true).clear_status);

    // A COMPLETED seed is not resumed on an ack'd pass either — the plan
    // forces `resume: false` before `seed_resume` is even consulted, and the
    // marker is cleared, so the relaunch is a genuine fresh seed.
    let acked_over_done = reinit_seed_plan(Some(&seed), Some("U1"), Some(&done), true);
    assert!(acked_over_done.armed);
    assert!(!acked_over_done.resume);
    assert!(acked_over_done.clear_status);
}

#[test]
fn the_attempt_marker_is_stamped_once_and_never_over_a_finished_seed() {
    let now = "2026-08-17T00:00:00+00:00";
    // First attempt: stamped with `now` plus what is being attempted.
    let patch = seed_marker_patch(None, SeedMode::Migrate, "Repository/offsite", now)
        .expect("first attempt stamps a marker");
    assert_eq!(patch["seed"]["startedAt"], serde_json::json!(now));
    assert_eq!(patch["seed"]["mode"], serde_json::json!("migrate"));
    assert_eq!(
        patch["seed"]["source"],
        serde_json::json!("Repository/offsite")
    );

    // A RELAUNCH preserves the original timestamp — the marker is a fact
    // about the first attempt, and rewriting it every retry would churn
    // resourceVersion and re-trigger the reconciler through its own watch.
    let existing = SeedStatus {
        started_at: Some("2026-08-16T00:00:00+00:00".into()),
        mode: Some(SeedMode::Migrate),
        source: Some("Repository/offsite".into()),
        ..SeedStatus::default()
    };
    assert!(
        seed_marker_patch(
            Some(&existing),
            SeedMode::Migrate,
            "Repository/offsite",
            now
        )
        .is_none(),
        "an unchanged marker must be a no-op, not a rewrite"
    );

    // A REPOINTED seed says what it is now attempting, keeping the original
    // attempt time (the backend may still hold the first attempt's leavings).
    let repointed = seed_marker_patch(Some(&existing), SeedMode::Blob, "S3", now)
        .expect("a repointed seed updates mode/source");
    assert_eq!(
        repointed["seed"]["startedAt"],
        serde_json::json!("2026-08-16T00:00:00+00:00")
    );
    assert_eq!(repointed["seed"]["mode"], serde_json::json!("blob"));

    // A COMPLETED seed never gets a new marker: `startedAt` and `seededAt`
    // must always describe the same attempt, or the resume decision has to
    // guess which.
    let done = SeedStatus {
        seeded_at: Some("2026-08-16T02:00:00+00:00".into()),
        ..existing.clone()
    };
    assert!(seed_marker_patch(Some(&done), SeedMode::Blob, "S3", now).is_none());
}

#[test]
fn the_resume_matrix_the_controller_relies_on() {
    // The four states the reconciler distinguishes, spelled out against the
    // SAME two fields the marker patch writes — this is the guard that
    // stops a migrate-resume writing into a repository kopiur never began
    // seeding.
    use kopiur_api::seed::{seed_armed, seed_resume};
    let armed = |uid: Option<&str>| {
        seed_armed(
            Some(&seed_spec(
                serde_json::json!({ "from": { "repository": { "name": "offsite" } } }),
            )),
            uid,
        )
    };
    let marker = |started: Option<&str>, seeded: Option<&str>| SeedStatus {
        started_at: started.map(str::to_string),
        seeded_at: seeded.map(str::to_string),
        ..SeedStatus::default()
    };

    // (1) FRESH seed: armed, no marker ⇒ no resume.
    assert!(armed(None));
    assert!(!seed_resume(armed(None), None));

    // (2) RETRY after a recorded attempt ⇒ resume.
    let attempted = marker(Some("2026-08-17T00:00:00Z"), None);
    assert!(seed_resume(armed(None), Some(&attempted)));

    // (3) ALREADY SEEDED: not armed at all (uniqueId pinned), and not a
    //     resume even if something asked.
    assert!(!armed(Some("uid-1")));
    assert!(!seed_resume(armed(Some("uid-1")), Some(&attempted)));

    // (4) ADOPTED repository — `spec.seed` standing in a GitOps manifest
    //     over a backend somebody else initialized. Armed (no uniqueId
    //     yet), but NO marker, so no resume: the mover reports the
    //     documented AlreadyInitialized no-op instead of copying over it.
    let adopted = marker(None, None);
    assert!(armed(None));
    assert!(!seed_resume(armed(None), Some(&adopted)));
}

#[test]
fn a_seed_interrupted_by_suspend_still_resumes_when_the_repository_wakes() {
    // `spec.suspend` returns before the bootstrap path entirely, so nothing
    // clears the marker: the Job keeps running, its result is consumed on
    // resume, and a relaunch after an interrupted attempt still resumes.
    use kopiur_api::seed::seed_resume;
    let mid_seed = SeedStatus {
        started_at: Some("2026-08-17T00:00:00Z".into()),
        mode: Some(SeedMode::Blob),
        source: Some("S3".into()),
        ..SeedStatus::default()
    };
    assert!(seed_resume(true, Some(&mid_seed)));
    // ...and the marker patch stays a no-op across the suspend/resume, so
    // waking the repository does not churn its status.
    assert!(
        seed_marker_patch(
            Some(&mid_seed),
            SeedMode::Blob,
            "S3",
            "2026-08-18T00:00:00Z"
        )
        .is_none()
    );
}
