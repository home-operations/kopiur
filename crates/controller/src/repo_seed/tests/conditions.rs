use super::*;

fn cond(
    type_: &str,
    status: &str,
    reason: &str,
) -> k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition {
    k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition {
        type_: type_.into(),
        status: status.into(),
        reason: reason.into(),
        message: "m".into(),
        observed_generation: None,
        last_transition_time: k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::now(),
        ),
    }
}

/// The three ways a stale `Seeded=False` used to survive onto a repository
/// it no longer describes. Conditions are upsert-only everywhere else, so
/// each of these left a permanent, self-contradicting block that no later
/// reconcile could clear.
#[test]
fn a_seeded_condition_that_no_longer_describes_anything_is_dropped() {
    use kopiur_api::consts as c;
    let keep = cond("Bootstrapped", "True", "Bootstrapped");
    let ready = cond("Ready", "True", "Bootstrapped");

    // (a) parked on WaitingForSeedSource, then the owner removes spec.seed
    //     and enables create — the repository goes Ready, and without the
    //     drop it carries a permanent phantom "blocked on Seeded=False".
    let parked = vec![
        keep.clone(),
        cond(
            c::SEEDED_CONDITION,
            "False",
            c::WAITING_FOR_SEED_SOURCE_REASON,
        ),
        ready.clone(),
    ];
    let out = drop_seed_condition(&parked);
    assert!(!out.iter().any(|x| x.type_ == c::SEEDED_CONDITION));
    assert_eq!(out.len(), 2, "only the Seeded condition is removed");
    assert_eq!(out[0].type_, "Bootstrapped");
    assert_eq!(out[1].type_, "Ready");

    // (b) spec.seed removed MID-FLIGHT: the running Job finishes, its
    //     result carries no seed outcome, and the repository would go Ready
    //     still claiming a copy is in progress.
    let seeding = vec![
        keep.clone(),
        cond(c::SEEDED_CONDITION, "False", c::SEEDING_REASON),
    ];
    assert!(
        !drop_seed_condition(&seeding)
            .iter()
            .any(|x| x.type_ == c::SEEDED_CONDITION)
    );

    // (c) a seed-armed bootstrap dying on a NON-seed failure: an
    //     `AuthFailure` against this repository's own backend says nothing
    //     about the seed, so `Seeded=False/Seeding` beside terminal
    //     `Failed` claims a copy is running when nothing is.
    let mid_seed_auth_failure = vec![
        cond("Bootstrapped", "False", "AuthFailure"),
        cond(c::SEEDED_CONDITION, "False", c::SEEDING_REASON),
    ];
    let out = drop_seed_condition(&mid_seed_auth_failure);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].reason, "AuthFailure", "the real story survives");

    // Idempotent, and a no-op when there is nothing to drop.
    assert_eq!(drop_seed_condition(&out).len(), 1);
    assert!(drop_seed_condition(&[]).is_empty());
}

/// MINOR-3: the relaunch must NOT overwrite a recorded failure with
/// `Seeding`, or every ~2-minute retry cycle becomes a fresh status
/// transition — and the failure Event and the `failed` metric are gated on
/// exactly that.
#[test]
fn a_recorded_seed_failure_suppresses_the_seeding_rewrite() {
    use kopiur_api::consts as c;
    // Every failure reason this build can write suppresses it...
    for reason in c::SEED_FAILURE_REASONS {
        assert!(
            seed_failure_recorded(&[cond(c::SEEDED_CONDITION, "False", reason)]),
            "{reason} must suppress the Seeding rewrite"
        );
    }
    // ...and the park/progress reasons do NOT (a park must be allowed to
    // advance to Seeding when the Job finally launches, and a re-poll of an
    // in-flight seed must be free to refresh its own message).
    assert!(!seed_failure_recorded(&[cond(
        c::SEEDED_CONDITION,
        "False",
        c::WAITING_FOR_SEED_SOURCE_REASON
    )]));
    assert!(!seed_failure_recorded(&[cond(
        c::SEEDED_CONDITION,
        "False",
        c::SEEDING_REASON
    )]));
    // A SUCCEEDED seed does not suppress anything either (polarity matters:
    // the reason set is only meaningful at `False`).
    assert!(!seed_failure_recorded(&[cond(
        c::SEEDED_CONDITION,
        "True",
        c::SEEDED_REASON
    )]));
    // Nor does a same-named reason on a DIFFERENT condition.
    assert!(!seed_failure_recorded(&[cond(
        "Bootstrapped",
        "False",
        c::SEED_SOURCE_EMPTY_REASON
    )]));
    assert!(!seed_failure_recorded(&[]));
}

#[test]
fn the_skew_message_names_every_step_including_the_stranded_job() {
    // The guard is terminal and nothing recycles the finished Job before
    // its ~1h TTL, so an operator who upgrades the image and stops there
    // sees no change for up to an hour and concludes the fix did not work.
    let m = crate::io::seed_mover_too_old_message();
    assert!(!m.contains("   "), "wrapped source whitespace: {m}");
    assert!(m.contains("upgrade the mover image"), "{m}");
    assert!(m.contains("delete the empty repository"), "{m}");
    assert!(m.contains("delete job"), "{m}");
    assert!(m.contains("discovery"), "{m}");
}

#[test]
fn the_seed_creds_prefix_is_distinct_from_the_repositorys_own() {
    // One bootstrap pod touches TWO repositories in migrate mode. A shared
    // prefix would make the source projection clobber this repository's own
    // `-creds-0` copy.
    let own = io::CredsPrefix::bootstrap("nas");
    let seed = io::CredsPrefix::seed("nas");
    assert_ne!(own.secret_name(0), seed.secret_name(0));
    assert_ne!(own.secret_name(1), seed.secret_name(1));
}
