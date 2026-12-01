use super::*;

// --- #458: kopia's own epoch floors ---------------------------------------
//
// Every floor here was verified against the pinned kopia 0.23.1 binary, not read off the
// source: `kopia repository set-parameters --epoch-advance-on-count=5` really does exit
// non-zero with "epoch advance on count too low", and because `set-parameters` MERGES the
// flags into the repository's existing parameters before validating the whole set, that one
// rejection also discards every other flag in the same call. That merge is why these are
// admission errors and not warnings: the reporter on #458 declared advanceOnCount: 5 and
// advanceOnSizeMiB: 2 alongside a legal minDuration, and lost the minDuration too.

#[test]
fn kopia_default_epoch_parameters_pass_admission() {
    // The floors must never tax the values kopia itself ships with (refresh 20m,
    // minDuration 24h, advanceOnCount 20, advanceOnSizeMiB 10, checkpointFrequency 7,
    // deleteParallelism 4) — a floor that rejects kopia's own defaults is a broken floor.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 24h\n    refreshFrequency: 20m\n    \
         advanceOnCount: 20\n    advanceOnSizeMiB: 10\n    checkpointFrequency: 7\n    \
         deleteParallelism: 4\n"
    ));
    assert!(
        validate_repository(&spec).is_empty(),
        "{:?}",
        validate_repository(&spec)
    );
}

#[test]
fn epoch_advance_on_count_below_kopias_floor_is_rejected() {
    // The reporter's exact value. kopia: "epoch advance on count too low".
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    advanceOnCount: 5\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty(), "advanceOnCount: 5 must be rejected");
    assert!(msg.contains("advanceOnCount"), "{msg}");
    assert!(msg.contains("10"), "must name the floor: {msg}");
    assert!(
        msg.contains("kopia rejects lower values"),
        "must say kopia enforces it: {msg}"
    );
    assert!(
        msg.contains("every parameter in the same apply"),
        "must say the whole call is refused: {msg}"
    );

    // Exactly at the floor is fine.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    advanceOnCount: 10\n"
    ));
    assert!(validate_repository(&spec).is_empty());
}

#[test]
fn epoch_advance_on_size_below_one_mib_is_rejected() {
    // 2 MiB — the reporter's other value — is LEGAL; only sub-MiB is not, and since the
    // field's unit is MiB the only sub-floor integers are 0 and negatives. Verified on
    // 0.23.1: `--epoch-advance-on-size-mb=-1` errors "epoch advance on size too low",
    // while `=0` is silently dropped by kopia's CLI as "no changes" — which is worse,
    // because the user sees success and nothing happens.
    for bad in ["0", "-1"] {
        let spec = repo_yaml(&format!(
            "{REPO_BASE}parameters:\n  epoch:\n    advanceOnSizeMiB: {bad}\n"
        ));
        let errs = validate_repository(&spec);
        let msg = format!("{errs:?}");
        assert!(!errs.is_empty(), "advanceOnSizeMiB: {bad} must be rejected");
        assert!(msg.contains("advanceOnSizeMiB"), "{msg}");
        assert!(msg.contains("kopia rejects lower values"), "{msg}");
    }

    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    advanceOnSizeMiB: 2\n"
    ));
    assert!(
        validate_repository(&spec).is_empty(),
        "2 MiB is above kopia's 1 MiB floor and must be accepted"
    );
}

#[test]
fn epoch_refresh_frequency_above_the_cleanup_safety_margin_is_rejected() {
    // kopia requires cleanupSafetyMargin >= 3 x refreshFrequency, and kopiur has NO
    // cleanupSafetyMargin field at all — so the margin is always kopia's 4h default and
    // any refresh above 80m is guaranteed to fail. Verified: `--epoch-refresh-frequency=90m`
    // errors "invalid cleanup safety margin, must be at least 3x epoch refresh frequency".
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    refreshFrequency: 90m\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty(), "refreshFrequency: 90m must be rejected");
    assert!(msg.contains("refreshFrequency"), "{msg}");
    assert!(msg.contains("80m"), "must name the ceiling: {msg}");
    assert!(
        msg.contains("cleanup safety margin"),
        "must quote kopia: {msg}"
    );

    // 80m is exactly 4h/3 — the boundary is inclusive.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    refreshFrequency: 80m\n"
    ));
    assert!(validate_repository(&spec).is_empty());
}

#[test]
fn min_duration_must_clear_both_the_absolute_and_the_refresh_derived_floor() {
    // (a) minDuration: 10m DECLARED ALONE fails on the live repository, even though 10m is
    // exactly kopia's absolute floor: the repository's untouched refresh of 20m makes
    // 20m x 3 = 60m > 10m, and kopia answers "epoch refresh period is too long, must be
    // 1/3 of minimal epoch duration or shorter". Verified on 0.23.1. This is the single
    // most confusing failure in the whole block, so the message has to spell out both fixes.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 10m\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(
        !errs.is_empty(),
        "minDuration: 10m declared alone always fails on the live repository"
    );
    assert!(msg.contains("minDuration"), "{msg}");
    assert!(msg.contains("60m"), "must name the derived floor: {msg}");
    assert!(
        msg.contains("refreshFrequency"),
        "must offer the other fix — lower the refresh: {msg}"
    );
    assert!(
        msg.contains("3 x refreshFrequency"),
        "must name kopia's rule: {msg}"
    );

    // (b) 60m alone clears 3 x kopia's 20m default.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 60m\n"
    ));
    assert!(
        validate_repository(&spec).is_empty(),
        "minDuration: 60m alone is exactly 3 x kopia's 20m refresh default"
    );

    // (c) 10m becomes legal the moment a small enough refresh is declared WITH it —
    // `--epoch-min-duration=10m --epoch-refresh-frequency=3m` genuinely succeeds.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 10m\n    refreshFrequency: 3m\n"
    ));
    assert!(
        validate_repository(&spec).is_empty(),
        "a declared refreshFrequency <= minDuration/3 makes 10m legal"
    );

    // (d) …but the ABSOLUTE 10m floor still bites: 5m + 1m satisfies the 3x rule and kopia
    // still refuses with "minimum epoch duration too low: 5m0s".
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 5m\n    refreshFrequency: 1m\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty(), "5m is below kopia's absolute 10m floor");
    assert!(msg.contains("kopia's minimum is 10m"), "{msg}");
}

#[test]
fn epoch_checkpoint_frequency_and_delete_parallelism_floors() {
    // checkpointFrequency is kopia's rule ("invalid epoch range compaction period", verified
    // with `--epoch-checkpoint-frequency=-1`); deleteParallelism is KOPIUR's own — kopia's
    // Validate() never looks at it — and the message must say so rather than imply kopia
    // would catch it.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    checkpointFrequency: 0\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty(), "checkpointFrequency: 0 must be rejected");
    assert!(msg.contains("kopia rejects lower values"), "{msg}");

    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    deleteParallelism: 0\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty(), "deleteParallelism: 0 must be rejected");
    assert!(msg.contains("no workers"), "must say why: {msg}");

    // 1 is the floor for both.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    checkpointFrequency: 1\n    deleteParallelism: 1\n"
    ));
    assert!(validate_repository(&spec).is_empty());
}

#[test]
fn a_parsed_zero_refresh_frequency_is_rejected() {
    // The #458 failure mode, surviving on the one epoch field that got a ceiling but no
    // floor. `parse_go_duration` accepts "0s"/"0" as a real zero, and kopia's
    // `setDurationParameter` is `if v == 0 { return }` — so the flag is dropped, `anyChange`
    // stays false, and the command exits 0 with `no changes`. Verified on 0.23.1: the
    // repository keeps its 20m and reports it.
    //
    // Downstream that is worse than a plain no-op: `EpochParametersSpec::from_api` renders
    // "0s", `dur_drift` compares 0 against 1_200_000_000_000 forever, so the flag is
    // re-sent on EVERY bootstrap while `status.parameters.epoch.refreshFrequency`
    // permanently disagrees with spec and the user sees success.
    for zero in ["0s", "0", "0m", "0h"] {
        let spec = repo_yaml(&format!(
            "{REPO_BASE}parameters:\n  epoch:\n    refreshFrequency: {zero:?}\n"
        ));
        let errs = validate_repository(&spec);
        let msg = format!("{errs:?}");
        assert!(
            !errs.is_empty(),
            "refreshFrequency: {zero:?} must be rejected"
        );
        assert!(msg.contains("refreshFrequency"), "{msg}");
        assert!(
            msg.contains("silently ignores"),
            "must say kopia drops it silently: {msg}"
        );
    }

    // The smallest NON-zero value stays valid — the floor must not tax anyone.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    refreshFrequency: 1s\n"
    ));
    assert!(validate_repository(&spec).is_empty());

    // And the sibling durations are already covered: minDuration: 0s falls to the 10m
    // branch rather than needing a zero rule of its own. Asserted so a future refactor
    // cannot quietly open that hole.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 0s\n"
    ));
    assert!(
        !validate_repository(&spec).is_empty(),
        "minDuration: 0s must still be rejected (by the 10m floor)"
    );
}

#[test]
fn the_derived_bounds_admit_that_they_assume_kopias_defaults() {
    // Both derived bounds can reject a call the LIVE repository would accept, because a pure
    // validator cannot read live state:
    //
    //  * the 80m ceiling assumes the 4h cleanupSafetyMargin default, but kopia's CLI exposes
    //    `--epoch-cleanup-safety-margin` — raise it to 23h out of band and 90m is legal
    //    (verified on 0.23.1);
    //  * the minDuration bound assumes the 20m refresh default, but applying
    //    `{minDuration: 60m, refreshFrequency: 5m}` and then dropping refreshFrequency from
    //    spec leaves the live 5m in place, which makes minDuration: 30m legal.
    //
    // The bounds stay (they are right for every repository kopiur itself configured), so the
    // MESSAGE has to own the assumption and point at where the live values are mirrored.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    refreshFrequency: 90m\n"
    ));
    let msg = format!("{:?}", validate_repository(&spec));
    assert!(
        msg.contains("status.parameters.epoch.cleanupSafetyMargin"),
        "must point at the mirrored live margin: {msg}"
    );
    assert!(
        msg.contains("assumed"),
        "must own the assumption rather than state it as fact: {msg}"
    );

    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 30m\n"
    ));
    let msg = format!("{:?}", validate_repository(&spec));
    assert!(
        msg.contains("status.parameters.epoch.refreshFrequency"),
        "must point at the mirrored live refresh: {msg}"
    );
    assert!(msg.contains("default"), "{msg}");
}

#[test]
fn the_suggested_refresh_frequency_never_breaks_its_own_ceiling() {
    // `minDuration / 3` is only the right suggestion while it stays under the 80m ceiling.
    // With minDuration: 300m the naive third is 100m, which the ceiling rejects — advice
    // that fails the very next admission is worse than no advice.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 300m\n    refreshFrequency: 200m\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty());
    assert!(
        !msg.contains("100m or less"),
        "must not suggest a refreshFrequency its own ceiling forbids: {msg}"
    );
    assert!(msg.contains("80m or less"), "capped at the ceiling: {msg}");
}

#[test]
fn a_min_duration_below_the_absolute_floor_explains_both_rules() {
    // `minDuration: 5m` alone violates BOTH bounds: the absolute 10m floor and the derived
    // 60m one. Reporting the 60m figure while explaining only the 10m rule mismatches
    // why-against-floor, and the old message withheld the fix that does work — 10m WITH a
    // small refreshFrequency. "Lowering refreshFrequency cannot help" is only true with
    // minDuration held fixed, which is not what the user is being asked to do.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 5m\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty());
    assert!(
        msg.contains("kopia's minimum is 10m"),
        "the absolute rule: {msg}"
    );
    assert!(
        msg.contains("3 x refreshFrequency"),
        "…and the derived rule, since the reported floor is the derived one: {msg}"
    );
    assert!(
        msg.contains("10m"),
        "must offer the 10m + small-refresh route that actually works: {msg}"
    );

    // Below 10m WITH a refresh small enough to satisfy the 3x rule, only the absolute rule
    // bites — and then the message must not drag in the derived one.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 5m\n    refreshFrequency: 1m\n"
    ));
    let msg = format!("{:?}", validate_repository(&spec));
    assert!(msg.contains("kopia's minimum is 10m"), "{msg}");
    assert!(
        !msg.contains("3 x refreshFrequency"),
        "the 3x rule is satisfied here and must not be blamed: {msg}"
    );
}

#[test]
fn the_zero_is_dropped_note_only_appears_for_a_zero() {
    // The note is ~230 characters about what kopia does with a `0`. On `advanceOnCount: 5`
    // it is simply not true of the value in hand, and it crowds out the part that is.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    advanceOnCount: 5\n"
    ));
    let msg = format!("{:?}", validate_repository(&spec));
    assert!(
        !msg.contains("silently ignore"),
        "a non-zero value must not carry the zero-is-dropped note: {msg}"
    );

    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    advanceOnCount: 0\n"
    ));
    let msg = format!("{:?}", validate_repository(&spec));
    assert!(
        msg.contains("silently ignore 0"),
        "a zero must still explain that kopia drops it silently: {msg}"
    );
}

#[test]
fn cluster_repository_rejects_the_same_epoch_floors() {
    // validate_repository_parameters is shared, but the two kinds have fully duplicated
    // reconcilers and this is the classic way half an API surface ships inert.
    let base = "backend: { filesystem: { path: /repo } }\n\
                encryption: { passwordSecretRef: { name: s, namespace: kopiur-system, key: KOPIA_PASSWORD } }\n\
                allowedNamespaces: { all: true }\n";
    // The reporter's exact declaration, on the kind they actually used.
    let spec: ClusterRepositorySpec = crate::testutil::from_yaml(&format!(
        "{base}parameters:\n  epoch:\n    minDuration: 6h\n    advanceOnCount: 5\n    \
         advanceOnSizeMiB: 2\n"
    ));
    let errs = validate_cluster_repository(&spec);
    let msg = format!("{errs:?}");
    assert_eq!(
        errs.len(),
        1,
        "only advanceOnCount is out of range — advanceOnSizeMiB: 2 and minDuration: 6h are \
         both legal: {msg}"
    );
    assert!(msg.contains("advanceOnCount"), "{msg}");

    let spec: ClusterRepositorySpec = crate::testutil::from_yaml(&format!(
        "{base}parameters:\n  epoch:\n    minDuration: 10m\n"
    ));
    assert!(
        !validate_cluster_repository(&spec).is_empty(),
        "the derived minDuration floor must apply to ClusterRepository too"
    );
}
