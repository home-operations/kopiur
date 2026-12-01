use super::*;

// --- #477: snapshot-delete batch admission -------------------------------

fn delete_caps(repo: usize, global: Option<usize>) -> DeleteCaps {
    DeleteCaps {
        repo: std::num::NonZeroUsize::new(repo).unwrap(),
        global: global.and_then(std::num::NonZeroUsize::new),
    }
}

/// Single-flight: a live batch for the repository parks the next wave.
#[test]
fn delete_admission_parks_while_a_batch_is_live() {
    let ledger = DeleteAdmissionLedger::default();
    let v = ledger.admit(
        "repo",
        "ns/wave-2",
        &observed(1, 1, &["ns/wave-1"]),
        delete_caps(1, None),
    );
    assert!(
        matches!(v, DeleteVerdict::Park { repo_live: 1, .. }),
        "{v:?}"
    );
    let v = ledger.admit(
        "repo",
        "ns/wave-1",
        &observed(0, 0, &[]),
        delete_caps(1, None),
    );
    assert!(matches!(v, DeleteVerdict::Admit(_)), "{v:?}");
}

/// The LIST-then-create race #477's throttle had: two concurrent member
/// reconciles both LIST an empty repository. The first admission's
/// reservation parks the second (a DIFFERENT wave) until the guard drops.
#[test]
fn concurrent_delete_admissions_for_one_repository_admit_one() {
    let ledger = DeleteAdmissionLedger::default();
    let empty = observed(0, 0, &[]);
    let first = ledger.admit("repo", "ns/wave-a", &empty, delete_caps(1, None));
    let DeleteVerdict::Admit(guard) = first else {
        panic!("the first admission must pass: {first:?}");
    };
    let second = ledger.admit("repo", "ns/wave-b", &empty, delete_caps(1, None));
    assert!(
        matches!(second, DeleteVerdict::Park { repo_live: 1, .. }),
        "{second:?}"
    );
    // Another repository is unaffected by this one's reservation.
    assert!(matches!(
        ledger.admit("other", "ns/wave-c", &empty, delete_caps(1, None)),
        DeleteVerdict::Admit(_)
    ));
    drop(guard);
    assert!(matches!(
        ledger.admit("repo", "ns/wave-b", &empty, delete_caps(1, None)),
        DeleteVerdict::Admit(_)
    ));
}

/// Two reconciles of the SAME wave compute the same Job name. A
/// reservation never counts against its own Job, so the second falls
/// through to the create's 409 dedup instead of parking needlessly.
#[test]
fn a_reservation_never_parks_its_own_job() {
    let ledger = DeleteAdmissionLedger::default();
    let empty = observed(0, 0, &[]);
    let _first = ledger.admit("repo", "ns/wave-a", &empty, delete_caps(1, None));
    assert!(matches!(
        ledger.admit("repo", "ns/wave-a", &empty, delete_caps(1, None)),
        DeleteVerdict::Admit(_)
    ));
}

#[test]
fn delete_admission_honors_a_raised_repository_cap() {
    let ledger = DeleteAdmissionLedger::default();
    let v = ledger.admit(
        "repo",
        "ns/w2",
        &observed(1, 1, &["ns/w1"]),
        delete_caps(2, None),
    );
    assert!(matches!(v, DeleteVerdict::Admit(_)), "{v:?}");
    let v = ledger.admit(
        "repo",
        "ns/w3",
        &observed(1, 1, &["ns/w1"]),
        delete_caps(2, None),
    );
    assert!(
        matches!(v, DeleteVerdict::Park { repo_live: 2, .. }),
        "{v:?}"
    );
}

/// The cluster-wide backstop counts every repository's batches, reserved
/// ones included (the old throttle's bare LIST could over-admit it).
#[test]
fn delete_admission_global_cap_spans_repositories() {
    let ledger = DeleteAdmissionLedger::default();
    let empty = observed(0, 0, &[]);
    let _a = ledger.admit("repo-a", "ns/a", &empty, delete_caps(1, Some(1)));
    let v = ledger.admit("repo-b", "ns/b", &empty, delete_caps(1, Some(1)));
    assert!(
        matches!(v, DeleteVerdict::Park { global_live: 1, .. }),
        "{v:?}"
    );
}

/// Once the LIST can see a reserved Job, observed truth supersedes the
/// promise (no double count), exactly like the mover pool.
#[test]
fn delete_admission_sweeps_reservations_the_list_can_see() {
    let ledger = DeleteAdmissionLedger::default();
    let DeleteVerdict::Admit(guard) =
        ledger.admit("repo", "ns/w1", &observed(0, 0, &[]), delete_caps(2, None))
    else {
        panic!("first admits");
    };
    std::mem::forget(guard); // a guard somehow held past the Job's creation
    let v = ledger.admit(
        "repo",
        "ns/w2",
        &observed(1, 1, &["ns/w1"]),
        delete_caps(2, None),
    );
    assert!(
        matches!(v, DeleteVerdict::Admit(_)),
        "w1 counted once, not twice: {v:?}"
    );
}
