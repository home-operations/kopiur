use super::*;

fn creds_refs(pairs: &[(&str, &str)]) -> HashSet<(String, String)> {
    pairs
        .iter()
        .map(|(ns, n)| (ns.to_string(), n.to_string()))
        .collect()
}

// --- stable copies of finished Snapshots (#240) ---------------------------

#[test]
fn stable_copy_of_a_finished_snapshot_is_reaped() {
    let s = stable_secret("media", "app-20260712-creds-0", "uid-1", 2 * HOUR);
    let picked = terminal_creds_candidates(
        std::slice::from_ref(&s),
        &uids(&["uid-1"]),
        &HashSet::new(),
        HOUR,
        NOW,
    );
    assert_eq!(secret_names(&picked), vec!["app-20260712-creds-0"]);
}

#[test]
fn stable_copy_of_a_running_snapshot_is_spared() {
    // The owner exists but has not finished: its mover Job may not even be born
    // yet (creds resolve before hooks and CSI staging, either of which can requeue
    // for a long time without a Job). Phase, not Job-absence, is the gate.
    let s = stable_secret("media", "app-20260712-creds-0", "uid-1", 2 * HOUR);
    assert!(
        terminal_creds_candidates(&[s], &HashSet::new(), &HashSet::new(), HOUR, NOW).is_empty(),
        "a copy whose owning Snapshot is not terminal must never be a candidate"
    );
}

#[test]
fn copies_of_long_lived_owners_are_never_reaped_by_the_sweep() {
    // THE churn guard. A Maintenance cron's or a SnapshotPolicy verification's
    // copy sits idle between slots — hours, or weeks for a monthly tier — with no
    // live Job. A kernel keyed on "no Job loads it" would delete it every pass and
    // the next run would re-project it: endless churn, and a swept counter that
    // never settles to zero, destroying the one signal that says this leak is shut.
    // They are bounded 1:1 by #234 and are not a leak. Only Snapshot owners here;
    // a Restore-owned copy belongs to `idle_restore_creds_candidates`.
    for kind in ["Maintenance", "SnapshotPolicy", "Restore"] {
        let mut s = stable_secret("media", "app-maint-creds-0", "uid-1", 30 * DAY);
        s.metadata.owner_references = Some(vec![owner_ref(kind, "uid-1", kopiur_api::GROUP)]);
        assert!(
            terminal_creds_candidates(&[s], &uids(&["uid-1"]), &HashSet::new(), HOUR, NOW)
                .is_empty(),
            "a {kind}-owned copy must never be swept"
        );
    }
}

#[test]
fn a_live_job_shields_a_finished_snapshots_copy() {
    // The mover stamps `Succeeded` from inside the pod, before the pod exits and
    // before the Job goes terminal — and with backoffLimit the Job can still
    // schedule a replacement pod that re-reads this very Secret via envFrom.
    // Terminal phase alone is NOT enough; the in-use test is the second gate.
    let s = stable_secret("media", "app-creds-0", "uid-1", 2 * HOUR);
    let live = creds_refs(&[("media", "app-creds-0")]);
    assert!(
        terminal_creds_candidates(
            std::slice::from_ref(&s),
            &uids(&["uid-1"]),
            &live,
            HOUR,
            NOW
        )
        .is_empty()
    );
}

#[test]
fn a_browse_sessions_copy_is_left_to_its_job() {
    // A browse session's copy is owned by the session Job, which garbage
    // collection removes it with. Even idle and old, and even if a Snapshot
    // with the same uid were terminal, neither kernel may take it: the pod
    // may still be reading through it.
    let mut s = stable_secret(
        "vaultwarden",
        "kopiur-browse-rustfs-0123abcd-creds-0",
        "job-uid",
        30 * DAY,
    );
    s.metadata.owner_references = Some(vec![owner_ref("Job", "job-uid", "batch")]);
    assert!(
        terminal_creds_candidates(
            std::slice::from_ref(&s),
            &uids(&["job-uid"]),
            &HashSet::new(),
            HOUR,
            NOW
        )
        .is_empty()
    );
    assert!(legacy_creds_candidates(&[s], &HashSet::new(), HOUR, NOW).is_empty());
}

#[test]
fn a_foreign_or_unowned_copy_is_never_reaped() {
    let terminal = uids(&["uid-1"]);
    // Owned by a Snapshot in someone else's API group (a same-named CRD).
    let mut foreign = stable_secret("media", "app-creds-0", "uid-1", 2 * HOUR);
    foreign.metadata.owner_references = Some(vec![owner_ref(
        "Snapshot",
        "uid-1",
        "snapshot.storage.k8s.io",
    )]);
    assert!(
        terminal_creds_candidates(&[foreign], &terminal, &HashSet::new(), HOUR, NOW).is_empty()
    );
    // No ownerRef at all (a user-crafted Secret wearing our labels).
    let mut orphan = stable_secret("media", "app-creds-0", "uid-1", 2 * HOUR);
    orphan.metadata.owner_references = None;
    assert!(terminal_creds_candidates(&[orphan], &terminal, &HashSet::new(), HOUR, NOW).is_empty());
    // Not the controller ownerRef.
    let mut not_controller = stable_secret("media", "app-creds-0", "uid-1", 2 * HOUR);
    not_controller.metadata.owner_references.as_mut().unwrap()[0].controller = Some(false);
    assert!(
        terminal_creds_candidates(&[not_controller], &terminal, &HashSet::new(), HOUR, NOW)
            .is_empty()
    );
}

#[test]
fn a_freshly_reprojected_copy_is_young_however_old_the_object_is() {
    // `stable_secret` pins creationTimestamp to 400 days ago — a copy that has
    // been refreshed in place for over a year. What matters is when a run last
    // WROTE it, which is what `projected-at` records; without it this Secret would
    // look ancient and be reaped out from under the run that just re-projected it.
    let just_written = stable_secret("media", "app-creds-0", "uid-1", 30);
    assert!(
        terminal_creds_candidates(
            &[just_written],
            &uids(&["uid-1"]),
            &HashSet::new(),
            HOUR,
            NOW
        )
        .is_empty()
    );
}

#[test]
fn the_creds_min_age_floor_survives_a_zeroed_knob() {
    // `min_age_secs` is shared with the work-spec ConfigMap sweep and legally
    // accepts 0. Zeroing it there must not strip the creds kernels' guard on the
    // project→create-Job window.
    let s = stable_secret("media", "app-creds-0", "uid-1", 60);
    assert!(terminal_creds_candidates(&[s], &uids(&["uid-1"]), &HashSet::new(), 0, NOW).is_empty());
    let old = stable_secret(
        "media",
        "app-creds-0",
        "uid-1",
        CREDS_MIN_AGE_FLOOR_SECS + 1,
    );
    assert_eq!(
        terminal_creds_candidates(&[old], &uids(&["uid-1"]), &HashSet::new(), 0, NOW).len(),
        1
    );
}

#[test]
fn the_two_creds_kernels_partition_the_population() {
    // Neither kernel may ever select the other's victim: every projected copy is
    // legacy (marker-less) XOR stable (marker-bearing), and a copy that fell
    // through both would leak forever while looking swept.
    let legacy = legacy_secret("media", "app-q-1751831000-creds-0", 2 * HOUR);
    let stable = stable_secret("media", "app-20260712-creds-0", "uid-1", 2 * HOUR);
    let all = vec![legacy, stable];
    let terminal = uids(&["uid-1"]);

    let by_legacy = secret_names(&legacy_creds_candidates(&all, &HashSet::new(), HOUR, NOW));
    let by_terminal = secret_names(&terminal_creds_candidates(
        &all,
        &terminal,
        &HashSet::new(),
        HOUR,
        NOW,
    ));
    assert_eq!(by_legacy, vec!["app-q-1751831000-creds-0"]);
    assert_eq!(by_terminal, vec!["app-20260712-creds-0"]);
    assert!(by_legacy.iter().all(|n| !by_terminal.contains(n)));
}

#[test]
fn the_kopia_ui_credential_mirror_is_outside_the_sweeps_selector() {
    // The sweep's in-use test reads JOBS only, so a non-Job consumer of a
    // `component=credentials` Secret would be invisible to it. The one such
    // consumer — the kopia web-UI Deployment — is safe purely because its mirrored
    // Secret carries a DIFFERENT component value, i.e. it never even enters the
    // list this sweep classifies. That is load-bearing and was untested.
    assert_ne!(
        CREDS_COMPONENT,
        crate::consts::SERVER_COMPONENT_VALUE,
        "the kopia-UI credential mirror must not share the projected-creds component \
             label, or the sweep would classify a Secret a live Deployment mounts"
    );
}

#[test]
fn live_env_from_reference_shields_the_secret() {
    // A live Job that loads `app-creds-0` via envFrom shields it — the
    // exact in-use test. Covers ANY consuming Job name (backup Job `app`,
    // a populate Restore's `app-populate`, …) without name algebra.
    let s = legacy_secret("media", "app-creds-0", 2 * HOUR);
    let live = creds_refs(&[("media", "app-creds-0")]);
    assert!(legacy_creds_candidates(std::slice::from_ref(&s), &live, HOUR, NOW).is_empty());
    // A reference from ANOTHER namespace is a different run's Secret.
    let live = creds_refs(&[("automation", "app-creds-0")]);
    assert_eq!(
        secret_names(&legacy_creds_candidates(
            std::slice::from_ref(&s),
            &live,
            HOUR,
            NOW
        )),
        vec!["app-creds-0"]
    );
    // A busy sibling Job that does NOT reference the copy never shields it
    // (the old name-prefix heuristic would have deferred healing forever).
    let live = creds_refs(&[("media", "app-hourly-q-1751831000-creds-0")]);
    assert_eq!(
        secret_names(&legacy_creds_candidates(&[s], &live, HOUR, NOW)),
        vec!["app-creds-0"]
    );
}

#[test]
fn job_env_from_secret_names_reads_containers_and_init_containers() {
    use k8s_openapi::api::batch::v1::JobSpec;
    use k8s_openapi::api::core::v1::{
        Container, EnvFromSource, PodSpec, PodTemplateSpec, SecretEnvSource,
    };
    let env_from = |name: &str| EnvFromSource {
        secret_ref: Some(SecretEnvSource {
            name: name.to_string(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let job = Job {
        spec: Some(JobSpec {
            template: PodTemplateSpec {
                spec: Some(PodSpec {
                    containers: vec![Container {
                        env_from: Some(vec![env_from("app-creds-0")]),
                        ..Default::default()
                    }],
                    init_containers: Some(vec![Container {
                        env_from: Some(vec![env_from("app-creds-1")]),
                        ..Default::default()
                    }]),
                    ..Default::default()
                }),
                ..Default::default()
            },
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(
        job_env_from_secret_names(&job),
        vec!["app-creds-0".to_string(), "app-creds-1".to_string()]
    );
    assert!(job_env_from_secret_names(&Job::default()).is_empty());
}
