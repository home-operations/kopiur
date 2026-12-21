use super::*;

#[test]
fn projection_decision_needs_both_gates() {
    assert_eq!(projection_decision(true, true), ProjectionDecision::Project);
    assert_eq!(
        projection_decision(true, false),
        ProjectionDecision::Deny(ProjectionDenyReason::OwnerNotAllowed)
    );
    for owner in [true, false] {
        assert_eq!(
            projection_decision(false, owner),
            ProjectionDecision::Deny(ProjectionDenyReason::ConsumerNotOptedIn)
        );
    }
}

/// Every (source namespace, consumer, owner) combination, against the job in
/// `team-a`. This is the rule backups have always followed; #893 was browse
/// following a different one.
#[test]
fn creds_placement_table() {
    use CredsPlacement as P;
    let cases: [(Option<&str>, bool, bool, P<'static>); 12] = [
        // Same namespace: loaded in place, gates irrelevant.
        (Some("team-a"), false, false, P::InPlace),
        (Some("team-a"), false, true, P::InPlace),
        (Some("team-a"), true, false, P::InPlace),
        (Some("team-a"), true, true, P::InPlace),
        // Elsewhere, consumer not opted in: the user's own same-named Secret.
        (Some("kopiur-system"), false, false, P::SelfManaged),
        (Some("kopiur-system"), false, true, P::SelfManaged),
        // Elsewhere, opted in: copy only when the owner allows it.
        (
            Some("kopiur-system"),
            true,
            true,
            P::Project {
                source_namespace: "kopiur-system",
            },
        ),
        (
            Some("kopiur-system"),
            true,
            false,
            P::Deny {
                source_namespace: "kopiur-system",
            },
        ),
        // No source namespace: self-managed unless a copy was asked for.
        (None, false, false, P::SelfManaged),
        (None, false, true, P::SelfManaged),
        (None, true, false, P::UnresolvedSource),
        (None, true, true, P::UnresolvedSource),
    ];
    for (src, consumer, owner, want) in cases {
        assert_eq!(
            creds_placement(src, "team-a", consumer, owner),
            want,
            "src={src:?} consumer={consumer} owner={owner}"
        );
    }
}
