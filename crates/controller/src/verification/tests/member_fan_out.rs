use super::*;

#[test]
fn selector_policy_fans_out_one_member_per_matched_pvc_under_both_strategies() {
    // THE #456 bug: one member with an EMPTY path. Every member must carry
    // the DERIVED path its backup was written under, and under the strategy
    // that source declares.
    for (strategy, want) in [
        ("PvcName", vec!["/pvc/data-a", "/pvc/data-b"]),
        (
            "PvcNamespacedName",
            vec!["/pvc/ns/data-a", "/pvc/ns/data-b"],
        ),
    ] {
        let policy = selector_policy(serde_json::json!([{
            "pvcSelector": { "labelSelector": { "matchLabels": { "app": "web" } } },
            "sourcePathStrategy": strategy,
        }]));
        let members = members_ok(
            &policy,
            &matched(&[(0, &[("ns", "data-a"), ("ns", "data-b")])]),
        );
        assert_eq!(paths(&members), want, "strategy {strategy}");
        assert!(
            members.iter().all(|m| m.member_tag.is_some()),
            "a 2-member fan-out must carry the member dimension"
        );
        assert_ne!(
            members[0].member_tag, members[1].member_tag,
            "distinct paths must get distinct member tags, or two members share one \
                 Job name and one stamp"
        );
    }
}

#[test]
fn verify_members_mirror_exactly_what_the_backup_side_mints() {
    // The invariant the whole fix rests on: verification must derive the
    // SAME set of kopia source paths `expand_sources` gives the backup. A
    // mixed `pvc` + `pvcSelector` policy backs up ONLY the selector members
    // — returning the union here would derive a path with no snapshots and
    // fail the whole policy.
    use kopiur_api::expand::{effective_source, expand_sources, strategy_for};
    let policy = selector_policy(serde_json::json!([
        { "pvc": { "name": "legacy" } },
        {
            "pvcSelector": { "labelSelector": { "matchLabels": { "app": "web" } } },
            "sourcePathStrategy": "PvcName",
        },
    ]));
    let m = matched(&[(1, &[("ns", "data-a"), ("ns", "data-b")])]);
    let backup: Vec<String> = expand_sources(&policy, "pg-1", &m)
        .expect("expansion")
        .expect("a selector policy expands")
        .iter()
        .map(|em| {
            let eff = effective_source(&policy, Some(&em.source)).expect("effective");
            eff.kopia_source_path(strategy_for(&policy.spec.sources[eff.index]))
                .expect("a PVC member always has a path")
        })
        .collect();
    assert_eq!(
        paths(&members_ok(&policy, &m)),
        backup,
        "the verify member paths must equal the backup member paths, exactly"
    );
    assert!(
        !backup.iter().any(|p| p == "/pvc/legacy"),
        "sanity: expand_sources skips the plain pvc source, so verification must too"
    );
}

#[test]
fn a_selector_matching_nothing_yields_no_members_so_nothing_is_spawned_or_stamped() {
    let policy = selector_policy(serde_json::json!([{
        "pvcSelector": { "labelSelector": { "matchLabels": { "app": "web" } } },
    }]));
    assert!(
        members_ok(&policy, &matched(&[(0, &[])])).is_empty(),
        "mirror SlotMintPlan::NothingMatched — never a pathless run that false-passes"
    );
    assert!(
        members_ok(&policy, &BTreeMap::new()).is_empty(),
        "an absent match entry is the same situation as an empty one"
    );
}

#[test]
fn non_selector_policies_keep_the_pre_fix_shape_but_one_pvc_selectors_do_not() {
    // A plain `pvc:`/`nfs:` policy: ONE member, no path of its own (the
    // identity kernel derives it from the governing source exactly as
    // before) and no member dimension.
    for sources in [
        serde_json::json!([{ "pvc": { "name": "data" } }]),
        serde_json::json!([{ "nfs": { "server": "h", "path": "/export" } }]),
        serde_json::json!([]),
    ] {
        let members = members_ok(&selector_policy(sources.clone()), &BTreeMap::new());
        assert_eq!(members.len(), 1, "{sources}");
        assert_eq!(members[0].source_path, None, "{sources}");
        assert_eq!(members[0].member_tag, None, "{sources}");
    }
    // A selector matching exactly ONE PVC is NOT collapsed to the flat
    // shape: it needs the derived path (that is the bug), and it needs
    // stamps-map mode so the pre-#456 false-pass `lastVerified` — which
    // also ANCHORS the next due slot — is cleared instead of deferring the
    // first real verification by up to a full deep period.
    let one = selector_policy(serde_json::json!([{
        "pvcSelector": { "labelSelector": { "matchLabels": { "app": "web" } } },
    }]));
    let members = members_ok(&one, &matched(&[(0, &[("ns", "only")])]));
    assert_eq!(paths(&members), vec!["/pvc/only"]);
    assert_eq!(
        members[0].member_tag.as_deref(),
        Some(member_tag("/pvc/only").as_str()),
        "a one-PVC selector keeps its member dimension"
    );
}

#[test]
fn a_one_pvc_selector_with_an_override_verifies_the_override_path() {
    // #456 review: this combination is a footgun but NOT refused at
    // admission, because with exactly one matched PVC it works — the
    // override wins, there is no collision for `expand_sources` to refuse,
    // and real snapshots exist at that path. Verification must therefore
    // check THAT path, not `/pvc/<name>` and not an empty one.
    let policy = selector_policy(serde_json::json!([{
        "pvcSelector": { "labelSelector": { "matchLabels": { "app": "web" } } },
        "sourcePathOverride": "/data",
    }]));
    let members = members_ok(&policy, &matched(&[(0, &[("ns", "only")])]));
    assert_eq!(paths(&members), vec!["/data"]);
    // A SECOND matching PVC makes the BACKUP itself refuse (both would land
    // on `/data`), so no further snapshot is minted. Verification still
    // derives the one shared path once — and deliberately keeps PASSING,
    // because the snapshots taken before the second PVC appeared are still
    // there. The loud signal for this drift is the refused schedule fire,
    // not verification; verification only fails where the path never
    // received a backup at all.
    let two = members_ok(&policy, &matched(&[(0, &[("ns", "a"), ("ns", "b")])]));
    assert_eq!(paths(&two), vec!["/data"]);
}

#[test]
fn two_selector_sources_on_one_path_verify_it_once_instead_of_twice() {
    // `expand_sources` REFUSES this (two backups would overwrite each
    // other); verification only reads, so it degrades to one run rather
    // than parking the policy on a fault the backup side already reports.
    let policy = selector_policy(serde_json::json!([
        { "pvcSelector": { "labelSelector": { "matchLabels": { "a": "1" } } } },
        { "pvcSelector": { "labelSelector": { "matchLabels": { "b": "2" } } } },
    ]));
    let members = members_ok(
        &policy,
        &matched(&[(0, &[("ns", "shared")]), (1, &[("ns", "shared")])]),
    );
    assert_eq!(paths(&members), vec!["/pvc/shared"]);
}

#[test]
fn the_member_tag_is_wide_enough_for_the_fan_out_cap() {
    // 24 bits over the 400-member cap collides about once in 200 policies
    // (79 800 pairs / 2^24) — and a collision is a member reported verified
    // without being read. The width is a calculation; pin it so a "tidy the
    // name up" edit has to argue with the math in MEMBER_TAG_HEX's doc.
    assert_eq!(MEMBER_TAG_HEX, 12, "12 hex = 48 bits");
    let t = member_tag("/pvc/data-a");
    assert_eq!(t.len(), MEMBER_TAG_HEX);
    assert!(
        t.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_uppercase()),
        "must be a label-safe, DNS-1123-safe slug: {t}"
    );
    assert_eq!(t, member_tag("/pvc/data-a"), "stable across reconciles");
    // The whole fan-out cap's worth of distinct paths stays distinct.
    let tags: BTreeSet<String> = (0..400)
        .map(|i| member_tag(&format!("/pvc/data-{i}")))
        .collect();
    assert_eq!(tags.len(), 400);
}

#[test]
fn a_member_tag_collision_is_refused_never_coalesced() {
    // Two DISTINCT paths on one tag. A real 48-bit collision cannot be
    // exhibited in a test — that is the width's entire purpose — so the
    // tagger is injected. What must never happen is the SILENT outcome:
    // one Job, one single-flight slot and one stamp shared by two members,
    // `lastVerified` advancing, and one PVC never verified in any tier.
    let err = tag_members(
        vec!["/pvc/data-a".to_string(), "/pvc/data-b".to_string()],
        |_| "cafebabe0000".to_string(),
    )
    .expect_err("a member-tag collision must be REFUSED, not coalesced");
    let msg = err.to_string();
    for needle in ["/pvc/data-a", "/pvc/data-b", "cafebabe0000"] {
        assert!(
            msg.contains(needle),
            "the refusal must name {needle}: {msg}"
        );
    }
    assert!(
        msg.contains("rename"),
        "a refusal with no remedy is a dead end: {msg}"
    );
    // Structural, so it holds on the slow cadence instead of hot-looping,
    // and it publishes a Warning Event rather than failing silently.
    assert_eq!(err.class(), crate::error::ErrorClass::Structural);
    assert!(!err.event_publish_futile());
    // The honest shape: real tags, in path order, all distinct.
    let ok = tag_members(
        vec!["/pvc/data-a".to_string(), "/pvc/data-b".to_string()],
        member_tag,
    )
    .expect("distinct paths get distinct tags");
    assert_eq!(paths(&ok), vec!["/pvc/data-a", "/pvc/data-b"]);
    assert_ne!(ok[0].member_tag, ok[1].member_tag);
    assert!(ok.iter().all(|m| m.member_tag.is_some()));
}

#[test]
fn the_widest_verify_job_name_is_still_a_valid_bounded_dns_label() {
    // The widened member tag eats into the policy-name budget, so pin the
    // worst case: both tags present, a policy name far over budget, the
    // deep tier (the longer `tag()`), and a 10-digit unix slot.
    let slot = DateTime::parse_from_rfc3339("2026-06-09T04:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let r6 = crate::naming::repo_tag6("Repository/backups/nas");
    let m = member_tag("/pvc/data-a");
    for policy in [
        "pg",
        "a-very-long-snapshot-policy-name-that-blows-the-dns-label-budget",
        &"p".repeat(253),
    ] {
        let n = verify_job_name(policy, VerifyTierKind::Deep, slot, Some(&r6), Some(&m));
        assert!(n.len() <= 52, "{n} is {} bytes", n.len());
        assert!(
            !n.starts_with('-') && !n.ends_with('-'),
            "not a DNS-1123 label: {n}"
        );
        assert!(
            n.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "not a DNS-1123 label: {n}"
        );
        // The tier must still be readable off the name, or `job_blocks_cell`
        // fails closed on every cell forever.
        let mut job = Job::default();
        job.metadata.name = Some(n.clone());
        assert_eq!(job_tier(&job), Some(VerifyTierKind::Deep), "{n}");
    }
    // Two members of one policy still get two names, even truncated.
    let long = &"p".repeat(253);
    assert_ne!(
        verify_job_name(long, VerifyTierKind::Deep, slot, Some(&r6), Some(&m)),
        verify_job_name(
            long,
            VerifyTierKind::Deep,
            slot,
            Some(&r6),
            Some(&member_tag("/pvc/data-b"))
        )
    );
}
