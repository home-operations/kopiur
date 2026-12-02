use super::*;

#[test]
fn every_gate_row_is_well_formed() {
    // Tripwire: a row added with an empty/typo'd string, or a polarity that
    // is neither True nor False, would make the gate silently unmatchable
    // on both sides of the contract.
    assert!(
        !STRUCTURAL_GATES.is_empty(),
        "the registry is the shared gate list; an empty one means doctor checks nothing"
    );
    for g in STRUCTURAL_GATES {
        assert!(
            !g.condition.is_empty(),
            "{g:?}: condition must be non-empty"
        );
        assert!(!g.reason.is_empty(), "{g:?}: reason must be non-empty");
        assert!(
            g.blocked_status == CONDITION_TRUE || g.blocked_status == CONDITION_FALSE,
            "{g:?}: blocked_status must be a Kubernetes condition status"
        );
        // The row must match itself and reject the opposite polarity.
        assert!(g.trips(g.condition, g.blocked_status), "{g:?}: self-match");
        let opposite = if g.blocked_status == CONDITION_TRUE {
            CONDITION_FALSE
        } else {
            CONDITION_TRUE
        };
        assert!(
            !g.trips(g.condition, opposite),
            "{g:?}: must not trip on the opposite polarity"
        );
        assert!(
            !g.trips("SomeOtherCondition", g.blocked_status),
            "{g:?}: must not trip on another condition type"
        );
    }
}

#[test]
fn a_live_condition_selects_exactly_one_row() {
    // The whole registry must be a FUNCTION of a live condition: one
    // (type, status, reason) triple in, at most one row out. Rows 2 and 3
    // share condition+status+scope and differ only by reason, so a
    // consumer filtering on `trips` alone would double-report a single
    // wedged Snapshot. `matches` is the matcher that cannot.
    for g in STRUCTURAL_GATES {
        let hits: Vec<_> = STRUCTURAL_GATES
            .iter()
            .filter(|c| c.matches(g.condition, g.blocked_status, g.reason))
            .collect();
        assert_eq!(hits.len(), 1, "{g:?}: must select exactly one row");
        assert_eq!(hits[0], g, "{g:?}: must select ITSELF");
    }

    // The concrete case the reviewer called out, spelled out end to end.
    let creds_secret: Vec<_> = STRUCTURAL_GATES
        .iter()
        .filter(|g| {
            g.matches(
                consts::CREDENTIALS_AVAILABLE_CONDITION,
                CONDITION_FALSE,
                consts::MISSING_CREDENTIALS_REASON,
            )
        })
        .collect();
    assert_eq!(creds_secret.len(), 1);
    assert_eq!(creds_secret[0].reason, consts::MISSING_CREDENTIALS_REASON);

    // ...and the coarse filter deliberately still matches BOTH rows, which
    // is why it must never be used to identify a row.
    let coarse = STRUCTURAL_GATES
        .iter()
        .filter(|g| g.trips(consts::CREDENTIALS_AVAILABLE_CONDITION, CONDITION_FALSE))
        .count();
    assert_eq!(coarse, 3, "`trips` is reason-agnostic by design");

    // An unregistered reason for a gated condition: `matches` finds
    // nothing, `trips` still flags it. That asymmetry is the reason
    // `trips` is kept rather than removed.
    assert!(!STRUCTURAL_GATES.iter().any(|g| g.matches(
        consts::CREDENTIALS_AVAILABLE_CONDITION,
        CONDITION_FALSE,
        "SomeFutureReason"
    )));
    assert!(
        STRUCTURAL_GATES
            .iter()
            .any(|g| g.trips(consts::CREDENTIALS_AVAILABLE_CONDITION, CONDITION_FALSE))
    );
}

#[test]
fn blocked_is_true_mirrors_the_status_string() {
    // The bool a registry-driven `upsert_condition` writer passes. Derived
    // from the row, never hand-translated per call site.
    for g in STRUCTURAL_GATES {
        assert_eq!(
            g.blocked_is_true(),
            g.blocked_status == CONDITION_TRUE,
            "{g:?}"
        );
    }
    // Both polarities are actually exercised by the live registry, so this
    // can never rot into a one-sided assertion.
    assert!(STRUCTURAL_GATES.iter().any(|g| g.blocked_is_true()));
    assert!(STRUCTURAL_GATES.iter().any(|g| !g.blocked_is_true()));
}

#[test]
fn gate_rows_are_unique_and_internally_consistent() {
    // A copy-paste duplicate would double-report the same block. Two rows
    // MAY share a condition+scope when the writer stamps different reasons
    // for it (CredentialsAvailable: missing Secret vs missing SA) — but
    // then they must agree on polarity and severity, or a diagnostic's
    // verdict would depend on which row it happened to match first.
    let mut seen: HashSet<(&str, &str, GateScope)> = HashSet::new();
    for g in STRUCTURAL_GATES {
        assert!(
            seen.insert((g.condition, g.reason, g.applies_to)),
            "{g:?}: duplicate condition+reason+scope row"
        );
    }
    for a in STRUCTURAL_GATES {
        for b in STRUCTURAL_GATES {
            if a.condition == b.condition && a.applies_to == b.applies_to {
                assert_eq!(
                    a.blocked_status, b.blocked_status,
                    "{a:?} / {b:?}: same condition+scope, different polarity"
                );
                assert_eq!(
                    a.severity, b.severity,
                    "{a:?} / {b:?}: same condition+scope, different severity"
                );
            }
        }
    }
}

#[test]
fn every_seeded_false_reason_this_build_writes_has_a_row() {
    // The `Seeded` condition is the one gated condition with a WIDE reason
    // set, and a partial registration is worse than none: a reason with no
    // row still trips `StructuralGate::trips`, so `kubectl kopiur doctor`
    // classifies it as UNREGISTERED and tells the operator "the operator is
    // newer than the plugin — upgrade the plugin". That would be a false
    // diagnosis handed to someone mid-disaster-recovery, whose actual
    // problem is a mis-pointed seed source.
    //
    // So: every reason this build can stamp on `Seeded=False` must select
    // exactly one row. The list is assembled from the three park/progress
    // reasons plus the shared failure set, so a new reason added to
    // `consts::SEED_FAILURE_REASONS` fails here until it is registered.
    let mut reasons: Vec<&str> = vec![
        consts::WAITING_FOR_SEED_SOURCE_REASON,
        consts::SEED_SOURCE_AUTH_CONFLICT_REASON,
        consts::SEEDING_REASON,
    ];
    reasons.extend_from_slice(consts::SEED_FAILURE_REASONS);
    for reason in reasons {
        let hits: Vec<_> = STRUCTURAL_GATES
            .iter()
            .filter(|g| g.matches(consts::SEEDED_CONDITION, CONDITION_FALSE, reason))
            .collect();
        assert_eq!(
            hits.len(),
            1,
            "Seeded=False reason `{reason}` selects {} rows, not 1 — doctor would report it \
                 as an unknown reason from a newer operator",
            hits.len()
        );
        assert!(hits[0].applies_to.covers_repository());
    }
    // Guard against the reverse rot: every registered `Seeded` row must be
    // one of those reasons, so a row nobody can write cannot linger.
    for g in STRUCTURAL_GATES
        .iter()
        .filter(|g| g.condition == consts::SEEDED_CONDITION)
    {
        assert!(
            g.reason == consts::WAITING_FOR_SEED_SOURCE_REASON
                || g.reason == consts::SEED_SOURCE_AUTH_CONFLICT_REASON
                || g.reason == consts::SEEDING_REASON
                || consts::SEED_FAILURE_REASONS.contains(&g.reason),
            "{g:?}: registered but not a reason this build writes"
        );
    }
}

/// Every `Seeded=False` failure reason must be EXPLAINED in the docs, not
/// just registered (#380).
///
/// The registry above guarantees `kubectl kopiur doctor` recognizes a
/// reason; it says nothing about whether a human who reads it can find out
/// what to do. These reasons surface in exactly one situation — a disaster
/// recovery that is not going well — so an unexplained one is worse here
/// than almost anywhere else in kopiur. The two pages are the two places
/// someone actually looks: the troubleshooting table (symptom → fix) and the
/// DR scenario (the reason table plus the retry/terminal contract).
///
/// A reason added to `consts::SEED_FAILURE_REASONS` — or to the
/// terminal-until-edited park set the body extends it with — fails here
/// until both pages mention it by name.
#[test]
fn every_seed_failure_reason_is_documented_on_both_user_facing_pages() {
    // CARGO_MANIFEST_DIR = crates/api; the docs tree is at the repo root.
    // Same relative-path approach `crates/api/tests/examples_match_crd_shapes.rs`
    // uses to reach `deploy/examples`.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for page in [
        "docs/src/content/docs/troubleshooting.mdx",
        "docs/src/content/docs/scenarios/dr-with-replicated-repository.mdx",
    ] {
        let path = root.join(page);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{page} must exist and be readable: {e}"));
        // The mover's failure classes, PLUS the one park reason that is
        // equally terminal-until-edited: a migrate-mode workload-identity
        // conflict is re-checked forever and never clears by itself, so
        // doctor prints it at someone who needs the same lookup. The two
        // progress/park reasons that DO clear on their own
        // (`Seeding`, `WaitingForSeedSource`) are deliberately not required
        // here — they describe motion, not a thing to look up.
        let documented: Vec<&str> = consts::SEED_FAILURE_REASONS
            .iter()
            .copied()
            .chain(std::iter::once(consts::SEED_SOURCE_AUTH_CONFLICT_REASON))
            .collect();
        for reason in documented {
            assert!(
                text.contains(reason),
                "{page} never mentions the `Seeded=False` reason `{reason}` — doctor will \
                     print it at a user who then has nowhere to look it up"
            );
        }
    }
}

/// X-15: an unregistered reason that trips a row's polarity classifies as
/// `Unregistered(that row)` and takes its severity; an exact reason is
/// `Known`; a non-blocking polarity or an out-of-scope kind is `None`.
#[test]
fn classify_unregistered_reason_returns_tripping_row() {
    let hit = classify(
        consts::MOVER_PERMITTED_CONDITION,
        CONDITION_FALSE,
        "ReasonFromANewerOperator",
        GateScope::covers_snapshot,
    );
    assert_eq!(hit, Some(GateMatch::Unregistered(&PRIVILEGED_MOVER_GATE)));
    assert_eq!(hit.map(GateMatch::severity), Some(GateSeverity::Fail));

    // A Warn row's unregistered trip stays a Warn.
    let warn = classify(
        consts::REPOSITORY_WRITABLE_CONDITION,
        REPOSITORY_READ_ONLY_GATE.blocked_status,
        "ReasonFromANewerOperator",
        |s| REPOSITORY_READ_ONLY_GATE.applies_to == s,
    )
    .expect("the read-only polarity is a gate");
    assert_eq!(warn.row(), &REPOSITORY_READ_ONLY_GATE);
    assert_eq!(warn.severity(), GateSeverity::Warn);

    // Every registered row classifies as itself.
    for row in STRUCTURAL_GATES {
        let covers_row: fn(GateScope) -> bool = |_| true;
        let got = classify(row.condition, row.blocked_status, row.reason, covers_row);
        assert_eq!(got, Some(GateMatch::Known(row)), "{row:?}");
    }

    assert_eq!(
        classify(
            consts::MOVER_PERMITTED_CONDITION,
            CONDITION_TRUE,
            "Permitted",
            GateScope::covers_snapshot
        ),
        None,
        "the healthy polarity is not a gate"
    );
    assert_eq!(
        classify(
            consts::MOVER_PERMITTED_CONDITION,
            CONDITION_FALSE,
            consts::PRIVILEGED_MOVER_NOT_PERMITTED_REASON,
            GateScope::covers_repository
        ),
        None,
        "a Snapshot/Restore gate is out of scope for a repository"
    );
}
