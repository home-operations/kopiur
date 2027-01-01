//! The seed init decision and seed outcomes (#380): when a seed runs, when
//! create fires, and how seed failures are reported.

use super::*;

#[test]
fn an_unopenable_repository_is_never_created_and_never_seeded_over() {
    // A repo exists here we can't open (wrong password), another writer
    // holds it, or the backend refused us. Creating risks a second
    // repository; seeding would write another cluster's data over a state
    // we could not even read. Both are unrecoverable mistakes, so neither
    // is ever attempted — for ANY combination of the two opt-ins.
    for class in [
        KopiaErrorClass::AuthFailure,
        KopiaErrorClass::Locked,
        KopiaErrorClass::AccessDenied,
        KopiaErrorClass::PermissionDenied,
        KopiaErrorClass::ServerAccessDenied,
        KopiaErrorClass::ServerCertificateUntrusted,
        KopiaErrorClass::UnsupportedOnServer,
    ] {
        for seed in [false, true] {
            for create in [false, true] {
                for uninit in [false, true] {
                    for resume in [false, true] {
                        assert_eq!(
                            bootstrap_init_action(
                                seed,
                                resume,
                                CreateGrant::from_flags(create, false),
                                Some(class),
                                uninit
                            ),
                            BootstrapInitAction::Fail,
                            "{class:?} seed={seed} resume={resume} create={create} uninit={uninit}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn an_armed_seed_runs_only_on_a_genuinely_uninitialized_backend() {
    // The `uninitialized` half is what keeps a mis-mounted volume from
    // being seeded over: a missing path classifies `NotFound` too ("no such
    // file or directory"), and only kopia's "repository not initialized"
    // proves the backend answered and is simply empty.
    assert_eq!(
        bootstrap_init_action(
            true,
            false,
            CreateGrant::Denied,
            Some(KopiaErrorClass::NotFound),
            true
        ),
        BootstrapInitAction::Seed
    );
    assert_eq!(
        bootstrap_init_action(
            true,
            false,
            CreateGrant::Denied,
            Some(KopiaErrorClass::NotFound),
            false
        ),
        BootstrapInitAction::Fail
    );
    // `auto_create` does not gate a seed either way — a seed is the
    // initialization the user explicitly asked for, not the create fallback.
    assert_eq!(
        bootstrap_init_action(
            true,
            false,
            CreateGrant::Enabled,
            Some(KopiaErrorClass::NotFound),
            true
        ),
        BootstrapInitAction::Seed
    );
    // A marker-bearing (resuming) seed over a backend that turns out to be
    // genuinely EMPTY still seeds from the start — the previous attempt died
    // before writing a format blob, or someone cleared it.
    assert_eq!(
        bootstrap_init_action(
            true,
            true,
            CreateGrant::Denied,
            Some(KopiaErrorClass::NotFound),
            true
        ),
        BootstrapInitAction::Seed
    );
}

#[test]
fn an_armed_seed_never_falls_back_to_creating_an_empty_repository() {
    // THE #380 invariant. Any class that is not a proven-empty backend must
    // Fail rather than Create: falling back would report a `Ready` but
    // EMPTY repository, which is the data-loss shape the feature exists to
    // prevent. Note `auto_create: true` throughout — the fallback is armed
    // and still must not fire — and both `resume` states, since neither may
    // reopen the create path.
    for class in ALL_CLASSES {
        for resume in [false, true] {
            assert_eq!(
                bootstrap_init_action(true, resume, CreateGrant::Enabled, Some(class), false),
                BootstrapInitAction::Fail,
                "no proof the backend is empty ⇒ neither create nor seed ({class:?}, resume={resume})"
            );
        }
    }
    // WITH the "backend is empty" proof, the outcome is exactly Seed for a
    // genuine NotFound and Fail for everything else — never Create.
    for class in ALL_CLASSES {
        for resume in [false, true] {
            let expected = if class == KopiaErrorClass::NotFound {
                BootstrapInitAction::Seed
            } else {
                BootstrapInitAction::Fail
            };
            assert_eq!(
                bootstrap_init_action(true, resume, CreateGrant::Enabled, Some(class), true),
                expected,
                "{class:?} resume={resume}"
            );
        }
    }
}

#[test]
fn a_resuming_seed_re_runs_over_an_already_initialized_repository() {
    // The connect SUCCEEDED — the repository exists and opens. Without
    // `resume` that is the documented standing no-op; WITH it, a previous
    // attempt left a copy unfinished and the seed must actually run, or the
    // retry Readies partial history (issue #380).
    assert_eq!(
        bootstrap_init_action(true, true, CreateGrant::Denied, None, false),
        BootstrapInitAction::Seed
    );
    assert_eq!(
        bootstrap_init_action(true, false, CreateGrant::Denied, None, false),
        BootstrapInitAction::Proceed
    );
    // `resume` is meaningless without a seed armed, and must never invent
    // work on a repository that simply connected.
    for resume in [false, true] {
        for auto_create in [false, true] {
            assert_eq!(
                bootstrap_init_action(
                    false,
                    resume,
                    CreateGrant::from_flags(auto_create, false),
                    None,
                    false
                ),
                BootstrapInitAction::Proceed,
                "resume={resume} auto_create={auto_create}"
            );
        }
    }
}

#[test]
fn resume_never_reaches_create_and_never_survives_the_denylist() {
    // Two invariants the resume edge must not weaken:
    //  * it is a SEED lever, never a create one;
    //  * a repository we cannot open is still never touched, marker or not.
    for class in ALL_CLASSES {
        for uninit in [false, true] {
            assert_ne!(
                bootstrap_init_action(true, true, CreateGrant::Enabled, Some(class), uninit),
                BootstrapInitAction::Create,
                "{class:?} uninit={uninit}"
            );
        }
    }
    for class in [
        KopiaErrorClass::AuthFailure,
        KopiaErrorClass::Locked,
        KopiaErrorClass::AccessDenied,
        KopiaErrorClass::PermissionDenied,
        KopiaErrorClass::ServerAccessDenied,
        KopiaErrorClass::ServerCertificateUntrusted,
        KopiaErrorClass::UnsupportedOnServer,
    ] {
        assert_eq!(
            bootstrap_init_action(true, true, CreateGrant::Enabled, Some(class), true),
            BootstrapInitAction::Fail,
            "{class:?}"
        );
    }
}

#[test]
fn the_already_initialized_outcome_is_emitted_only_when_not_resuming() {
    // The testable core of the mover-skew invariant: every seed-armed
    // SUCCESS carries a `seed` block, so its presence proves this mover
    // image understood `spec.seed`.
    let seed = sample_seed(false);
    let outcome = already_initialized_outcome(Some(&seed)).expect("a no-op outcome");
    assert!(!outcome.performed);
    assert_eq!(outcome.mode, crate::workspec::SeedModeSpec::Blob);
    assert_eq!(outcome.source, "S3");
    assert!(outcome.snapshot_count.is_none());

    // RESUMING: none here, because the seed is about to actually run and
    // will report what it did. Emitting the no-op alongside a real run is
    // the one way this could report a seed that never happened.
    assert!(already_initialized_outcome(Some(&sample_seed(true))).is_none());

    // No seed armed ⇒ nothing to acknowledge.
    assert!(already_initialized_outcome(None).is_none());
}

#[test]
fn without_a_seed_the_decision_is_exactly_the_old_create_gate() {
    // `should_attempt_create` is now this function's Create arm; the two
    // must agree for every class and both opt-in states, so the #380
    // refactor cannot have changed a single pre-existing decision.
    for class in ALL_CLASSES {
        for create in [false, true] {
            for uninit in [false, true] {
                let creates = bootstrap_init_action(
                    false,
                    false,
                    CreateGrant::from_flags(create, false),
                    Some(class),
                    uninit,
                ) == BootstrapInitAction::Create;
                assert_eq!(
                    creates,
                    should_attempt_create(CreateGrant::from_flags(create, false), class, false),
                    "{class:?} create={create} uninit={uninit}"
                );
            }
        }
    }
}

#[test]
fn a_seed_outcome_round_trips_and_distinguishes_the_no_op() {
    let performed = SeedOutcome::performed(
        crate::workspec::SeedModeSpec::Migrate,
        "ClusterRepository/offsite".into(),
        42,
        Some(42),
    );
    assert!(performed.performed);
    let v = serde_json::to_value(&performed).unwrap();
    assert_eq!(v["mode"], "migrate");
    assert_eq!(v["source"], "ClusterRepository/offsite");
    assert_eq!(v["snapshotCount"], 42);
    assert_eq!(v["snapshotsCopied"], 42);
    let back: SeedOutcome = serde_json::from_value(v).unwrap();
    assert_eq!(back, performed);

    // The already-initialized no-op still names mode + source (the
    // controller renders `status.seed` from them), but carries no counts:
    // nothing was opened, so reporting zero would be a lie.
    let noop = SeedOutcome::already_initialized(crate::workspec::SeedModeSpec::Blob, "S3".into());
    assert!(!noop.performed);
    assert!(noop.snapshot_count.is_none());
    assert!(noop.snapshots_copied.is_none());
    let v = serde_json::to_value(&noop).unwrap();
    assert!(v.get("snapshotCount").is_none());
    assert!(v.get("snapshotsCopied").is_none());
    assert_eq!(serde_json::from_value::<SeedOutcome>(v).unwrap(), noop);

    // A blob copy moves storage, not manifests — no per-snapshot count.
    let blob = SeedOutcome::performed(crate::workspec::SeedModeSpec::Blob, "S3".into(), 7, None);
    assert_eq!(blob.snapshot_count, Some(7));
    assert!(blob.snapshots_copied.is_none());
}

#[test]
fn a_bootstrap_result_carries_its_seed_outcome_and_still_decodes_old_wire() {
    let r = BootstrapResult::ready(false, Some("abc".into()), Some(3), vec![], false, 0, None)
        .with_seed(Some(SeedOutcome::performed(
            crate::workspec::SeedModeSpec::Blob,
            "S3".into(),
            3,
            None,
        )));
    let v = serde_json::to_value(&r).unwrap();
    assert_eq!(v["seed"]["mode"], "blob");
    assert_eq!(v["seed"]["performed"], true);
    // A blob seed leaves `created` false — only the create fallback creates.
    assert_eq!(v["created"], false);
    assert_eq!(serde_json::from_value::<BootstrapResult>(v).unwrap(), r);

    // Old wire (and every unseeded bootstrap): no `seed` key at all, which
    // must decode to `None` and re-serialize without one.
    let old = r#"{"success":true,"created":true,"uniqueId":"abc","snapshotCount":0,
                       "snapshots":[],"snapshotsTruncated":false}"#;
    let parsed: BootstrapResult = serde_json::from_str(old).unwrap();
    assert!(parsed.seed.is_none());
    assert!(serde_json::to_value(&parsed).unwrap().get("seed").is_none());
}

#[test]
fn seed_failures_are_retryable_and_carry_no_partial_outcome() {
    // D9 plus the two the resume contract added: a dead or empty mirror, an
    // incomplete migrate, and a repository an interrupted seed left empty
    // all route to the controller's recycle arm and retry every couple of
    // minutes — the promptness disaster recovery wants — rather than needing
    // a spec edit like `not_initialized` does. The last two are retryable
    // ONLY because the controller's marker + `resume` make the retry
    // actually re-run the copy; see their class docs.
    for (result, class) in [
        (
            BootstrapResult::seed_source_not_found(),
            SEED_SOURCE_NOT_FOUND_CLASS,
        ),
        (
            BootstrapResult::seed_source_empty(),
            SEED_SOURCE_EMPTY_CLASS,
        ),
        (
            BootstrapResult::seed_incomplete(
                2,
                5,
                "a@b:/c@2026-01-01T00:00:00Z",
                "kopia reported x",
            ),
            SEED_INCOMPLETE_CLASS,
        ),
        (BootstrapResult::seed_left_empty(), SEED_LEFT_EMPTY_CLASS),
    ] {
        assert!(!result.success, "{class}");
        // A failure never reports a seed outcome: a half-populated one would
        // read as a seed that partly worked.
        assert!(result.seed.is_none(), "{class}");
        let failure = result.failure.expect("failure block");
        assert_eq!(failure.kopia_error_class, class);
        assert!(failure.retry_recommended, "{class} must be retryable");
        assert!(!failure.message.is_empty(), "{class}");
    }
    // The pre-existing sentinel is unchanged: it needs a spec change, so it
    // is deliberately NOT retryable.
    let r = BootstrapResult::not_initialized();
    let f = r.failure.expect("failure block");
    assert_eq!(f.kopia_error_class, REPOSITORY_NOT_INITIALIZED_CLASS);
    assert!(!f.retry_recommended);
    assert_eq!(f.message, REPOSITORY_NOT_INITIALIZED_MESSAGE);
}

#[test]
fn a_seed_that_left_the_repository_empty_is_refused() {
    // The backstop for the one path the source-side gates cannot see: an
    // earlier seed initialized the backend and then died, so the retry's
    // connect SUCCEEDS, the seed reports a no-op, and the repository would
    // go Ready with no history — #380 re-entered through the back door.
    assert!(seed_left_repository_empty(true, false, 0));
    // A repository that actually holds history is fine.
    assert!(!seed_left_repository_empty(true, false, 1));
    // The explicit opt-out switches the guard off, exactly as it does for
    // the source-side empty gate.
    assert!(!seed_left_repository_empty(true, true, 0));
    // And a bootstrap with no seed armed is untouched: an empty repository
    // is the ordinary outcome of `spec.create.enabled` on a fresh backend.
    assert!(!seed_left_repository_empty(false, false, 0));
}

#[test]
fn the_left_empty_failure_is_retryable_under_the_resume_contract() {
    // Reclassified once `resume` existed: with it, the next bootstrap
    // re-runs the copy against the already-initialized backend instead of
    // reporting the no-op, so an interrupted seed CONVERGES. The remedy
    // changed with the classification — it must no longer tell anyone to
    // delete a repository kopiur is about to finish filling.
    let r = BootstrapResult::seed_left_empty();
    assert!(!r.success);
    assert!(r.seed.is_none());
    let f = r.failure.expect("failure block");
    assert_eq!(f.kopia_error_class, SEED_LEFT_EMPTY_CLASS);
    assert!(f.retry_recommended);
    // what
    assert!(f.message.contains("zero snapshots"), "{}", f.message);
    // why it happened
    assert!(f.message.contains("earlier seed attempt"), "{}", f.message);
    // fix: kopiur retries itself; the operator tunes the deadline
    assert!(f.message.contains("resumes the copy"), "{}", f.message);
    assert!(f.message.contains("activeDeadlineSeconds"), "{}", f.message);
    assert!(
        f.message.contains("spec.seed.allowEmptySource: true"),
        "{}",
        f.message
    );
    // The OLD remedy must be gone: with resume, deleting the backend
    // repository destroys the partial copy the next attempt would finish.
    // Matched on the imperative, since the new text mentions deletion only
    // to forbid it ("nothing at the backend should be deleted").
    assert!(
        !f.message.contains("delete the half-initialized repository"),
        "the pre-resume remedy is still in the message: {}",
        f.message
    );
    assert!(
        f.message
            .contains("nothing at the backend should be deleted"),
        "{}",
        f.message
    );
    assert!(!f.message.contains("   "), "{}", f.message);
}

#[test]
fn every_seed_failure_message_says_what_why_and_how_to_fix_it() {
    let not_found = BootstrapResult::seed_source_not_found()
        .failure
        .unwrap()
        .message;
    // what
    assert!(
        not_found.contains("holds no kopia repository"),
        "{not_found}"
    );
    // fix: the overwhelmingly common cause is a wrong prefix
    assert!(not_found.contains("spec.seed.from"), "{not_found}");
    assert!(not_found.contains("prefix"), "{not_found}");

    let empty = BootstrapResult::seed_source_empty()
        .failure
        .unwrap()
        .message;
    // what + why it is refused rather than silently accepted
    assert!(empty.contains("zero snapshots"), "{empty}");
    assert!(empty.contains("Ready"), "{empty}");
    // fix: name the exact override field
    assert!(
        empty.contains("spec.seed.allowEmptySource: true"),
        "{empty}"
    );

    let incomplete = BootstrapResult::seed_incomplete(
        2,
        5,
        "mydb@prod:/pvc@t",
        "kopia reported 1 problem(s), see the pod logs. One of them: BLOB not found",
    )
    .failure
    .unwrap()
    .message;
    // what: the counts and a sample of what did not arrive
    assert!(incomplete.contains("2 of 5"), "{incomplete}");
    assert!(incomplete.contains("mydb@prod:/pvc@t"), "{incomplete}");
    // why, in kopia's own words, and where the rest is
    assert!(incomplete.contains("BLOB not found"), "{incomplete}");
    assert!(incomplete.contains("pod logs"), "{incomplete}");
    // fix: retrying is safe and copies only the remainder
    assert!(
        incomplete.contains("only missing snapshots"),
        "{incomplete}"
    );

    // Authored through a bash heredoc, not a Python one — the wrapped-
    // whitespace defect that hit the C1 error literals would show up here.
    for msg in [not_found, empty, incomplete] {
        assert!(!msg.contains("   "), "wrapped source whitespace: {msg}");
    }
}
