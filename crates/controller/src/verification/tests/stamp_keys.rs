use super::*;

// --- stamp keys -----------------------------------------------------------

#[test]
fn stamp_key_shapes_and_a_total_parser() {
    assert_eq!(stamp_key(None, None), None, "flat lastVerified");
    assert_eq!(
        stamp_key(Some("Repository/ns/nas"), None).as_deref(),
        Some("Repository/ns/nas"),
        "#368 wire, unchanged"
    );
    assert_eq!(
        stamp_key(None, Some("abc123")).as_deref(),
        Some("#abc123"),
        "single-repo fan-out: an EMPTY repo segment"
    );
    assert_eq!(
        stamp_key(Some("Repository/ns/nas"), Some("abc123")).as_deref(),
        Some("Repository/ns/nas#abc123")
    );
    // Total: every shape round-trips, and a garbage key never panics.
    assert_eq!(
        parse_stamp_key("Repository/ns/nas"),
        ("Repository/ns/nas", None)
    );
    assert_eq!(parse_stamp_key("#abc123"), ("", Some("abc123")));
    assert_eq!(
        parse_stamp_key("Repository/ns/nas#abc123"),
        ("Repository/ns/nas", Some("abc123"))
    );
    assert_eq!(parse_stamp_key(""), ("", None));
    assert_eq!(parse_stamp_key("#"), ("", Some("")));
    assert_eq!(parse_stamp_key("a#b#c"), ("a#b", Some("c")));
}

#[test]
fn the_member_path_is_what_makes_the_discovered_unlock_match() {
    // WIRING guard for the #168 escape hatch (#456 review). The unlock
    // compares a member's resolved identity against what the catalog
    // recorded for a discovered/replicated row, and the catalog records the
    // PER-MEMBER kopia source path (`status.snapshot.identity.sourcePath`,
    // straight off the kopia manifest). So `run_verify_steps` must resolve
    // each member's identity with THAT member's own derived path.
    //
    // Passing `None` instead — the obvious-looking simplification — is
    // fail-CLOSED: the keys would systematically disagree, no adopted row
    // would ever match, and the escape hatch would be silently dead
    // forever with nothing to notice it. That is exactly the failure this
    // asserts against.
    let policy = selector_policy(serde_json::json!([{
        "pvcSelector": { "labelSelector": { "matchLabels": { "app": "web" } } },
        "sourcePathStrategy": "PvcName",
    }]));
    let members = members_ok(
        &policy,
        &matched(&[(0, &[("ns", "data-a"), ("ns", "data-b")])]),
    );
    assert_eq!(members.len(), 2);

    // What the catalog holds: one adopted row per member, recorded at the
    // member's own path under the policy's identity.
    let catalog: BTreeSet<IdentityKey> = members
        .iter()
        .map(|m| {
            identity_key(&kopiur_api::common::ResolvedIdentity {
                username: "pg".into(),
                hostname: "ns".into(),
                source_path: m.source_path.clone(),
            })
        })
        .collect();
    assert_eq!(catalog.len(), 2, "two distinct recorded identities");

    // The composition `run_verify_steps` performs, per member.
    for m in &members {
        let resolved = crate::snapshot_policy::config_identity_for_path(
            &policy,
            "ns",
            None,
            m.source_path.as_deref(),
        )
        .expect("identity resolves");
        assert_eq!(
            resolved.source_path, m.source_path,
            "the member's own path must ride through to the identity verbatim"
        );
        assert!(
            catalog.contains(&identity_key(&resolved)),
            "member {:?} must match its own adopted row",
            m.source_path
        );
    }

    // And the negative: resolving with `None` produces ONE address for both
    // members that matches NEITHER row, so the hatch would never open.
    let pathless = crate::snapshot_policy::config_identity_for_path(&policy, "ns", None, None)
        .expect("identity resolves");
    assert!(
        !catalog.contains(&identity_key(&pathless)),
        "passing None would silently kill the escape hatch: {:?} vs {catalog:?}",
        identity_key(&pathless)
    );
}

#[test]
fn the_catalog_probe_asks_only_about_gated_members_and_is_skipped_when_none_are() {
    let key = |p: &str| {
        identity_key(&kopiur_api::common::ResolvedIdentity {
            username: "pg".into(),
            hostname: "ns".into(),
            source_path: Some(p.to_string()),
        })
    };
    let a = key("/pvc/data-a");
    let b = key("/pvc/data-b");

    // Every member already has its own successful backup: no adopted row
    // could change any outcome, so the paged LIST is skipped entirely (an
    // empty wanted set short-circuits `discovered_identity_index` before
    // any request).
    assert!(
        probe_identities(&[(true, a.clone()), (true, b.clone())]).is_empty(),
        "an all-verified repository must not be re-read every reconcile"
    );

    // Only the gated member is asked about — which is also what lets
    // `discovered_identities` drop every irrelevant row and stop as soon as
    // it has them all.
    assert_eq!(
        probe_identities(&[(true, a.clone()), (false, b.clone())]),
        std::iter::once(b.clone()).collect::<BTreeSet<_>>()
    );
    assert_eq!(
        probe_identities(&[(false, a.clone()), (false, b.clone())]),
        [a, b].into_iter().collect::<BTreeSet<_>>()
    );
    assert!(probe_identities(&[]).is_empty());
}

#[test]
fn the_discovered_unlock_is_keyed_on_identity_not_merely_on_the_repository() {
    // #456 review: the escape hatch used to be "this repository holds SOME
    // discovered/replicated row", with no identity filter. That is the
    // ORDINARY state of a new policy on a shared repository (see
    // `AdoptionSummary::last_scan_unmatched`), so it unlocked verification
    // for an identity with no manifest at all — and once a quick verify
    // that covered nothing became terminal, that meant a FAILED verify Job
    // every slot until the first own backup landed.
    let id = |u: &str, h: &str, p: Option<&str>| kopiur_api::common::ResolvedIdentity {
        username: u.to_string(),
        hostname: h.to_string(),
        source_path: p.map(str::to_string),
    };
    // What a shared repository's catalog looks like to a brand-new policy:
    // plenty of rows, none of them this member's.
    let foreign: BTreeSet<IdentityKey> = [
        id("other", "ns", Some("/pvc/theirs")),
        id("pg", "otherns", Some("/pvc/data-a")),
        id("pg", "ns", Some("/pvc/data-z")),
    ]
    .iter()
    .map(identity_key)
    .collect();
    let mine = identity_key(&id("pg", "ns", Some("/pvc/data-a")));
    assert!(
        !foreign.contains(&mine),
        "a foreign catalog must NOT unlock this member"
    );
    assert!(
        !verification_unlocked(false, foreign.contains(&mine)),
        "so the gate stays closed until this member's own first backup"
    );
    // An adopted repository that really does hold THIS identity still
    // unlocks — the escape hatch #168 added must keep working.
    let adopted: BTreeSet<IdentityKey> = std::iter::once(mine.clone()).collect();
    assert!(verification_unlocked(false, adopted.contains(&mine)));

    // All three components matter, and `None` is NOT `Some("")`: a pathless
    // identity is a different kopia address from one with an empty path.
    for other in [
        id("pg", "ns", None),
        id("pg", "ns", Some("")),
        id("pg", "ns2", Some("/pvc/data-a")),
        id("pg2", "ns", Some("/pvc/data-a")),
    ] {
        assert_ne!(
            identity_key(&other),
            mine,
            "{other:?} must not be treated as the same identity"
        );
    }
}

#[test]
fn repo_keys_are_hash_free_so_the_separator_is_unambiguous() {
    // `parse_stamp_key` splits on the LAST '#'. That is only total because a
    // repository key cannot contain one. Asserted over REAL `repo_key`
    // output (not a hand-written string) across every ref shape, plus the
    // member tag's own alphabet, so a future key format that admitted '#'
    // fails here instead of silently pruning a live stamp every reconcile.
    for r in [
        rref("Repository", Some("ns"), "nas"),
        rref("Repository", None, "nas"),
        rref("ClusterRepository", None, "offsite"),
        rref("ClusterRepository", Some("ignored"), "offsite"),
    ] {
        let key = kopiur_api::common::repo_key(&r, "ns");
        assert!(!key.contains('#'), "repo key {key:?} must be '#'-free");
        // And it round-trips through the pair unchanged.
        let stamp = stamp_key(Some(&key), Some("abc123")).expect("keyed");
        assert_eq!(parse_stamp_key(&stamp), (key.as_str(), Some("abc123")));
    }
    let tag = member_tag("/pvc/data#weird");
    assert!(
        tag.chars().all(|c| c.is_ascii_hexdigit()),
        "the member tag must stay hex ({tag}) — it is the segment AFTER the separator"
    );
}

#[test]
fn the_prune_keeps_member_keys_and_drops_only_dead_cells() {
    // The #368 prune kept a key only when it equalled a current REPO key
    // exactly, so it deleted every member-keyed stamp on the next
    // reconcile — `lastVerified` never advanced and a due deep verify
    // re-fired every slot forever.
    let repos: BTreeSet<&str> = ["Repository/ns/a", "Repository/ns/b"].into_iter().collect();
    let members: BTreeSet<&str> = ["m1", "m2"].into_iter().collect();
    for live in [
        "Repository/ns/a#m1",
        "Repository/ns/a#m2",
        "Repository/ns/b#m1",
    ] {
        assert!(
            stamp_key_live(live, &repos, &members),
            "{live} must survive"
        );
    }
    for dead in [
        "Repository/ns/a",      // bare key, but the policy fans out now
        "Repository/ns/c#m1",   // repository left the spec
        "Repository/ns/a#gone", // PVC no longer matches
    ] {
        assert!(
            !stamp_key_live(dead, &repos, &members),
            "{dead} must be pruned"
        );
    }
    // Single-repo fan-out: the repo segment is the empty string.
    let single: BTreeSet<&str> = [""].into_iter().collect();
    assert!(stamp_key_live("#m1", &single, &members));
    assert!(!stamp_key_live("#m9", &single, &members));
    // No member dimension: the bare repo key is the live shape, and a
    // leftover member key is dead.
    let none: BTreeSet<&str> = BTreeSet::new();
    assert!(stamp_key_live("Repository/ns/a", &repos, &none));
    assert!(!stamp_key_live("Repository/ns/a#m1", &repos, &none));
}
