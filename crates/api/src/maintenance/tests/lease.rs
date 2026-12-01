use super::*;

#[test]
fn lease_identity_is_hostname_safe_and_stable() {
    let (user, host) = kopia_lease_identity("kopiur/media/My_App.x");
    assert_eq!(user, "kopiur");
    assert_eq!(host, "kopiur-media-my-app-x");
    // Long leases cap at a DNS label and never end with '-'.
    let (_, host) = kopia_lease_identity(&format!("kopiur/{}/x", "n".repeat(100)));
    assert!(host.len() <= 63, "{host}");
    assert!(!host.ends_with('-'), "{host}");
    // Deterministic.
    assert_eq!(
        kopia_owner_for_lease("kopiur/media/nas"),
        kopia_owner_for_lease("kopiur/media/nas")
    );
}

#[test]
fn free_lease_is_claimed_regardless_of_policy() {
    for p in [
        TakeoverPolicy::Never,
        TakeoverPolicy::PromptCondition,
        TakeoverPolicy::Force,
    ] {
        assert_eq!(lease_action(p, false), LeaseAction::Claim);
    }
}

#[test]
fn held_lease_dispatches_by_policy() {
    assert_eq!(
        lease_action(TakeoverPolicy::Never, true),
        LeaseAction::Yield
    );
    assert_eq!(
        lease_action(TakeoverPolicy::PromptCondition, true),
        LeaseAction::Prompt
    );
    assert_eq!(
        lease_action(TakeoverPolicy::Force, true),
        LeaseAction::Takeover
    );
}

#[test]
fn takeover_policy_serializes_to_expected_strings() {
    assert_eq!(
        serde_json::to_value(TakeoverPolicy::Never).unwrap(),
        "Never"
    );
    assert_eq!(
        serde_json::to_value(TakeoverPolicy::PromptCondition).unwrap(),
        "PromptCondition"
    );
    assert_eq!(
        serde_json::to_value(TakeoverPolicy::Force).unwrap(),
        "Force"
    );
    assert_eq!(TakeoverPolicy::default(), TakeoverPolicy::Never);
}

// --- M6: cluster-qualified maintenance lease -----------------------------

#[test]
fn managed_lease_covers_all_four_arms() {
    assert_eq!(
        managed_lease(RepositoryKind::Repository, "media", "nas", None),
        "kopiur/media/nas"
    );
    assert_eq!(
        managed_lease(RepositoryKind::Repository, "media", "nas", Some("east")),
        "kopiur/east/media/nas"
    );
    assert_eq!(
        managed_lease(RepositoryKind::ClusterRepository, "ignored", "shared", None),
        "kopiur/clusterrepository/shared"
    );
    assert_eq!(
        managed_lease(
            RepositoryKind::ClusterRepository,
            "ignored",
            "shared",
            Some("east")
        ),
        "kopiur/east/clusterrepository/shared"
    );
}

#[test]
fn legacy_lease_shapes_are_byte_identical_to_pre_m6() {
    // 3-segment namespaced-Repository format: unchanged.
    assert_eq!(
        kopia_lease_identity("kopiur/media/nas"),
        ("kopiur".to_string(), "kopiur-media-nas".to_string())
    );
    // 3-segment ClusterRepository format: unchanged.
    assert_eq!(
        kopia_lease_identity("kopiur/clusterrepository/shared"),
        (
            "kopiur".to_string(),
            "kopiur-clusterrepository-shared".to_string()
        )
    );
    // 2-segment hand-authored owner: unchanged (falls through to legacy).
    assert_eq!(
        kopia_lease_identity("kopia-operator/nas-primary"),
        (
            "kopiur".to_string(),
            "kopia-operator-nas-primary".to_string()
        )
    );
    // Mixed-case/punctuation whole-string sanitization: unchanged.
    let (user, host) = kopia_lease_identity("kopiur/media/My_App.x");
    assert_eq!(user, "kopiur");
    assert_eq!(host, "kopiur-media-my-app-x");
    // Long legacy leases still cap at a DNS label and never end with '-'.
    let (_, host) = kopia_lease_identity(&format!("kopiur/{}/x", "n".repeat(100)));
    assert!(host.len() <= 63, "{host}");
    assert!(!host.ends_with('-'), "{host}");
}

/// Hardening (fix round 1): a hand-authored `Ownership.owner` that HAPPENS
/// to be 4 `/`-separated segments must NOT be mistaken for one of
/// `managed_lease`'s generated cluster-qualified formats — those are always
/// `"kopiur"`-first-segment. Without this gate, an owner like `a/b/c/d`
/// would silently change derivation from the legacy `a-b-c-d` to the
/// dot-joined `a.b.c.d` across an operator upgrade, and with
/// `takeoverPolicy: Never` maintenance would then yield forever.
#[test]
fn four_segment_non_kopiur_lease_is_legacy_byte_identical_to_pre_m6() {
    assert_eq!(
        kopia_lease_identity("a/b/c/d"),
        ("kopiur".to_string(), "a-b-c-d".to_string())
    );
    // Still legacy even when the segments individually look plausible.
    assert_eq!(
        kopia_lease_identity("east/media/nas/extra"),
        ("kopiur".to_string(), "east-media-nas-extra".to_string())
    );
}

#[test]
fn cluster_qualified_lease_is_dot_joined_and_injective() {
    // Verbatim dot-join for already-clean generated segments.
    assert_eq!(
        kopia_lease_identity("kopiur/east/media/nas"),
        ("kopiur".to_string(), "kopiur.east.media.nas".to_string())
    );
    assert_eq!(
        kopia_lease_identity("kopiur/east/clusterrepository/shared"),
        (
            "kopiur".to_string(),
            "kopiur.east.clusterrepository.shared".to_string()
        )
    );

    // Adversarial: a '-' inside a segment must not be forgeable into a
    // fake '.' boundary (the whole-string collapse this replaces would
    // make these two leases collide).
    assert_ne!(
        kopia_lease_identity("kopiur/east-prod/db/x").1,
        kopia_lease_identity("kopiur/east/prod-db/x").1
    );

    // Two 32-char clusters sharing a 31-char prefix must stay distinct —
    // the old cap-at-63 truncation would have collided these.
    let cluster_a = format!("{}x", "a".repeat(31));
    let cluster_b = format!("{}y", "a".repeat(31));
    assert_eq!(cluster_a.len(), 32);
    assert_eq!(cluster_b.len(), 32);
    let lease_a = format!("kopiur/{cluster_a}/media/nas");
    let lease_b = format!("kopiur/{cluster_b}/media/nas");
    assert_ne!(
        kopia_lease_identity(&lease_a).1,
        kopia_lease_identity(&lease_b).1
    );

    // Dots land in the hostname, and the shared identity-shape validator
    // (kopia's username/hostname contract) accepts them: dots are
    // explicitly permitted, only '@'/':'/whitespace/control chars/length
    // are rejected.
    let (_, host) = kopia_lease_identity("kopiur/east/media/nas");
    assert!(host.contains('.'));
    assert!(crate::validate::validate_identity_component("hostname", &host).is_ok());
}

#[test]
fn lease_held_by_other_table() {
    let lease = "kopiur/east/media/nas";
    let alias = "kopiur/media/nas";
    let mine = kopia_owner_for_lease(lease);
    let alias_owner = kopia_owner_for_lease(alias);

    // empty current: never-run repo, never "held by another".
    assert!(!lease_held_by_other("", lease, &[]));
    assert!(!lease_held_by_other("", lease, &[alias.to_string()]));
    // own owner: not held by another, with or without aliases configured.
    assert!(!lease_held_by_other(&mine, lease, &[]));
    assert!(!lease_held_by_other(&mine, lease, &[alias.to_string()]));
    // a registered alias's owner: treated as self (migration path).
    assert!(!lease_held_by_other(
        &alias_owner,
        lease,
        &[alias.to_string()]
    ));
    // the SAME owner string, but the alias isn't registered: foreign.
    assert!(lease_held_by_other(&alias_owner, lease, &[]));
    // a genuinely foreign owner, with an unrelated alias configured: foreign.
    assert!(lease_held_by_other(
        "someone@else",
        lease,
        &[alias.to_string()]
    ));
}
