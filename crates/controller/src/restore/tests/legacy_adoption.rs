use super::*;

/// A claiming PVC, for [`legacy_claimant`]'s table.
fn adoption_claimant(
    name: &str,
    uid: &str,
    bound: bool,
) -> k8s_openapi::api::core::v1::PersistentVolumeClaim {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "v1",
        "kind": "PersistentVolumeClaim",
        "metadata": { "name": name, "namespace": "ns", "uid": uid },
        "spec": { "volumeName": if bound { "pv-1" } else { "" } },
        "status": { "phase": if bound { "Bound" } else { "Pending" } }
    }))
    .expect("valid PVC")
}

/// #443 review item 4 — the upgrade path's claimant selection, which is the only
/// new logic in it.
///
/// The failing shape is the REPORTER'S OWN cluster after upgrade: N claimants,
/// exactly one populated (the pre-fan-out driver could only ever fill the first
/// LIST hit). Adopting nothing there re-drives the populated claim, which reads
/// `NothingToPopulate` and relabels it `TargetAlreadyBound` — "no restore ran;
/// delete the PVC" — over the volume holding the restored data.
#[test]
fn legacy_adoption_picks_the_one_claim_the_pre_fanout_driver_was_about() {
    let primes = |names: &[&str]| -> std::collections::BTreeSet<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    };

    // 1. A surviving uid-keyed prime names the claim mid-handshake exactly —
    //    bound or not, and regardless of how many claimants there are.
    let mid = vec![
        adoption_claimant("data-a", "uid-a", false),
        adoption_claimant("data-b", "uid-b", true),
    ];
    assert_eq!(
        legacy_claimant(&mid, &primes(&["prime-uid-a"]))
            .map(kube::ResourceExt::name_any)
            .as_deref(),
        Some("data-a")
    );

    // 2. N claimants, no prime, exactly ONE bound: the reporter's state.
    let reporter = vec![
        adoption_claimant("data-a", "uid-a", true),
        adoption_claimant("data-b", "uid-b", false),
        adoption_claimant("data-c", "uid-c", false),
    ];
    assert_eq!(
        legacy_claimant(&reporter, &primes(&[]))
            .map(kube::ResourceExt::name_any)
            .as_deref(),
        Some("data-a"),
        "the populated PVC must be adopted, not relabelled TargetAlreadyBound"
    );

    // 3. A lone BOUND claimant — the ordinary single-PVC upgrade.
    let lone_bound = vec![adoption_claimant("data", "uid", true)];
    assert!(legacy_claimant(&lone_bound, &primes(&[])).is_some());

    // 4. A lone UNBOUND claimant is NOT adopted. That is a `Completed` populator
    //    whose claim was deleted and re-applied; pre-#443 it was re-populated on
    //    the next pass, and adopting `Populated` onto it would settle a claim
    //    that never got its volume.
    let lone_unbound = vec![adoption_claimant("data", "uid", false)];
    assert!(legacy_claimant(&lone_unbound, &primes(&[])).is_none());

    // 5. Several bound, no prime: the old driver could not have populated more
    //    than one, so the extras were bound by something else and we cannot tell
    //    which is ours. Adopt nothing; every claimant drives fresh.
    let ambiguous = vec![
        adoption_claimant("data-a", "uid-a", true),
        adoption_claimant("data-b", "uid-b", true),
    ];
    assert!(legacy_claimant(&ambiguous, &primes(&[])).is_none());
    // 6. None bound at all: nothing was ever populated.
    let none_bound = vec![
        adoption_claimant("data-a", "uid-a", false),
        adoption_claimant("data-b", "uid-b", false),
    ];
    assert!(legacy_claimant(&none_bound, &primes(&[])).is_none());
}

/// #443 review item 8 — adoption must not fire on a brand-new `Restore`. A new
/// populator parks `Pending`/`AwaitingPvcDataSourceRef` with the sentinel
/// `target.pvcPrime: awaiting-claim`; its first claim would otherwise "adopt"
/// that park, spend a Job GET and log that a pre-fan-out status was adopted.
#[test]
fn only_a_pre_fanout_status_is_adopted() {
    let status = |v: serde_json::Value| -> kopiur_api::RestoreStatus {
        serde_json::from_value(v).expect("valid RestoreStatus")
    };

    // The zero-claim park a BRAND-NEW populator writes: not legacy.
    assert!(!is_legacy_populator_status(&status(serde_json::json!({
        "phase": "Pending",
        "target": { "pvcPrime": "awaiting-claim" }
    }))));
    assert!(!is_legacy_populator_status(&status(
        serde_json::json!({ "phase": "Resolving" })
    )));

    // A pinned top-level `resolved` is written only by the pre-fan-out path.
    assert!(is_legacy_populator_status(&status(serde_json::json!({
        "phase": "Pending",
        "resolved": { "kopiaSnapshotID": "k1" }
    }))));
    // …as is any phase past resolution.
    for phase in ["Restoring", "Completed", "Failed"] {
        assert!(
            is_legacy_populator_status(&status(serde_json::json!({ "phase": phase }))),
            "{phase}"
        );
    }
    // A phase this build cannot read is evidence of a NEWER operator, which
    // would have written `claims` — not of a legacy one.
    assert!(!is_legacy_populator_status(&status(
        serde_json::json!({ "phase": "Staging" })
    )));
    // Anything that already has claims is emphatically not legacy.
    assert!(!is_legacy_populator_status(&status(serde_json::json!({
        "phase": "Completed",
        "claims": { "data": { "phase": "Populated" } }
    }))));
}

/// #443 final review, Important 2 — the status alone is not a sufficient
/// adoption signal, so [`legacy_adoption`] adds a second one.
///
/// The pre-fan-out pass was `ensure_prime_pvc` → `run_restore_mover` (creates
/// `{restore}-populate`) → `patch_status(Restoring)`. A `helm upgrade` rollout
/// terminates the old operator at an ARBITRARY instant, so an in-flight populate
/// is routinely left with the prime AND the Job created and the status still
/// `Pending`. Gating on the status alone skipped adoption there and drove the
/// claim `Fresh`, launching a SECOND mover into the prime `{restore}-populate`
/// was still writing.
///
/// `status.target.pvcPrime` cannot be that signal: the legacy driver only ever
/// wrote the `awaiting-claim` sentinel there, never a real prime name.
#[test]
fn an_in_flight_legacy_populate_is_adopted_from_its_live_prime() {
    let status = |v: serde_json::Value| -> kopiur_api::RestoreStatus {
        serde_json::from_value(v).expect("valid RestoreStatus")
    };
    let primes = |names: &[&str]| -> std::collections::BTreeSet<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    };
    let claimants = vec![adoption_claimant("data", "uid-a", false)];

    // 1. A terminal legacy status adopts on the status alone, prime or not.
    for phase in ["Restoring", "Completed", "Failed"] {
        assert_eq!(
            legacy_adoption(
                &status(serde_json::json!({ "phase": phase })),
                &claimants,
                &primes(&[])
            ),
            LegacyAdoption::PreFanoutStatus,
            "{phase}"
        );
    }

    // 2. THE UPGRADE WINDOW: the old operator created `prime-uid-a` and the
    //    `{restore}-populate` Job, then died before writing `Restoring`. The
    //    status is the ordinary zero-claim park — sentinel included, which is
    //    why the sentinel is useless as a signal — and the live prime is the
    //    only evidence there is.
    assert_eq!(
        legacy_adoption(
            &status(serde_json::json!({
                "phase": "Pending",
                "target": { "pvcPrime": "awaiting-claim" }
            })),
            &claimants,
            &primes(&["prime-uid-a"])
        ),
        LegacyAdoption::InFlightPrime
    );
    // …and with no phase written at all, which is the same window one patch
    // earlier.
    assert_eq!(
        legacy_adoption(
            &status(serde_json::json!({})),
            &claimants,
            &primes(&["prime-uid-a"])
        ),
        LegacyAdoption::InFlightPrime
    );

    // 3. A brand-new `Restore`: no prime, no legacy status. Adopting here would
    //    "adopt" the park a zero-claim pass just wrote.
    assert_eq!(
        legacy_adoption(
            &status(serde_json::json!({
                "phase": "Pending",
                "target": { "pvcPrime": "awaiting-claim" }
            })),
            &claimants,
            &primes(&[])
        ),
        LegacyAdoption::No
    );

    // 4. A prime whose claimant is GONE is an orphan for the reaper, not an
    //    in-flight handshake — the prime name is uid-keyed, so it cannot belong
    //    to any live claimant here.
    assert_eq!(
        legacy_adoption(
            &status(serde_json::json!({ "phase": "Pending" })),
            &claimants,
            &primes(&["prime-uid-departed"])
        ),
        LegacyAdoption::No
    );

    // 5. A status that already carries `claims` is a NEWER write, never legacy —
    //    otherwise every ordinary in-flight fan-out pass, which always has a live
    //    prime for a live claimant, would re-adopt itself.
    assert_eq!(
        legacy_adoption(
            &status(serde_json::json!({
                "phase": "Restoring",
                "claims": { "data": { "phase": "Populating" } }
            })),
            &claimants,
            &primes(&["prime-uid-a"])
        ),
        LegacyAdoption::No
    );
}

/// The adopted record must carry the legacy Job even when the status has no
/// phase — that `job` field is the whole point of adopting in the upgrade
/// window, because it is what drives the claim `LegacyShared` instead of
/// `Fresh`. And the `awaiting-claim` PARK SENTINEL must never be copied into the
/// record as if it were a prime name.
#[test]
fn an_adopted_in_flight_claim_records_the_legacy_job_and_drops_the_sentinel() {
    let status = |v: serde_json::Value| -> kopiur_api::RestoreStatus {
        serde_json::from_value(v).expect("valid RestoreStatus")
    };
    let consumer = adoption_claimant("data", "uid-a", false);

    let record = adopt_legacy_claim(
        &status(serde_json::json!({
            "phase": "Pending",
            "target": { "pvcPrime": AWAITING_CLAIM_SENTINEL }
        })),
        &consumer,
        Some("r-populate"),
    )
    .expect("an in-flight legacy claim adopts");
    assert_eq!(record.job.as_deref(), Some("r-populate"));
    assert_eq!(record.phase, Some(kopiur_api::RestoreClaimPhase::Pending));
    assert_eq!(
        record.pvc_prime, None,
        "the park sentinel is not a prime name and must not outlive adoption"
    );
    assert_eq!(record.uid.as_deref(), Some("uid-a"));

    // No phase at all still adopts, conservatively, as `Pending`.
    let no_phase = adopt_legacy_claim(
        &status(serde_json::json!({})),
        &consumer,
        Some("r-populate"),
    )
    .expect("a phase-less legacy status still adopts");
    assert_eq!(no_phase.phase, Some(kopiur_api::RestoreClaimPhase::Pending));
    assert_eq!(no_phase.job.as_deref(), Some("r-populate"));

    // A REAL prime name is still carried through untouched.
    let real = adopt_legacy_claim(
        &status(serde_json::json!({
            "phase": "Restoring",
            "target": { "pvcPrime": "prime-uid-a" }
        })),
        &consumer,
        None,
    )
    .expect("adopts");
    assert_eq!(real.pvc_prime.as_deref(), Some("prime-uid-a"));
}

/// #443 review item 5 — an adopted `{restore}-populate` Job carries no
/// `claimKey`, so when its DEFERRED source resolves the mover pins the
/// TOP-LEVEL `status.resolved`. Adoption snapshots that field exactly once (when
/// it is typically still unpinned), so without a fallback the finalize reads
/// `None` and records "provisioned an empty volume" over a real restore.
///
/// A `Fresh` claim must NEVER take that fallback: its mover writes only
/// `status.claims.<pvc>.resolved`, and reading the top level would let it
/// inherit a sibling's — or a legacy — pin and report the wrong snapshot.
#[test]
fn only_an_adopted_legacy_job_reads_the_top_level_pin() {
    let snapshot = resolved_with(Some(ResolutionOutcome::Snapshot), Some("k9"));
    let empty = resolved_with(Some(ResolutionOutcome::NoSnapshot), None);

    // LegacyShared with nothing of its own: the top-level pin its own mover wrote.
    assert_eq!(
        claim_finalize_pin(
            JobNameReuse::LegacyShared,
            None,
            None,
            Some(snapshot.clone())
        ),
        Some(snapshot.clone())
    );
    // Fresh with nothing of its own: NO fallback — an absent pin stays absent.
    assert_eq!(
        claim_finalize_pin(JobNameReuse::Fresh, None, None, Some(snapshot.clone())),
        None
    );
    // The claim's own pin always wins over both.
    for reuse in [JobNameReuse::Fresh, JobNameReuse::LegacyShared] {
        assert_eq!(
            claim_finalize_pin(
                reuse,
                Some(empty.clone()),
                Some(snapshot.clone()),
                Some(snapshot.clone())
            ),
            Some(empty.clone())
        );
        // …then the record carried into the pass.
        assert_eq!(
            claim_finalize_pin(reuse, None, Some(empty.clone()), Some(snapshot.clone())),
            Some(empty.clone())
        );
    }
}
