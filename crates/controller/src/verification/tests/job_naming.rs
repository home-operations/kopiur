use super::*;

#[test]
fn verify_job_name_is_deterministic_and_bounded() {
    let slot = DateTime::parse_from_rfc3339("2026-06-09T04:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let n = verify_job_name("postgres-data", VerifyTierKind::Quick, slot, None, None);
    assert!(n.len() <= 52);
    assert!(n.starts_with("postgres-data-vfy-q-"));
    assert_eq!(
        n,
        verify_job_name("postgres-data", VerifyTierKind::Quick, slot, None, None)
    );
    // Quick vs deep differ.
    assert_ne!(
        n,
        verify_job_name("postgres-data", VerifyTierKind::Deep, slot, None, None)
    );
    // Long names truncate+hash within budget.
    let long = "a-very-long-snapshot-policy-name-that-blows-the-dns-label-budget";
    assert!(verify_job_name(long, VerifyTierKind::Deep, slot, None, None).len() <= 52);
}

#[test]
fn a_central_verify_job_name_tells_same_named_policies_apart() {
    let slot = DateTime::parse_from_rfc3339("2026-06-09T04:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let central = io::RepoJobSite::Central {
        namespace: "kopiur-system".into(),
    };
    let name = |site: &io::RepoJobSite, ns: &str, policy: &str| {
        verify_job_name(
            &verify_name_key(site, ns, policy),
            VerifyTierKind::Deep,
            slot,
            Some("abc123"),
            Some("0123456789ab"),
        )
    };

    // In-namespace: the key is the policy name, so the Job name is
    // byte-identical to every earlier release (slot continuity).
    assert_eq!(
        verify_name_key(&io::RepoJobSite::InNamespace, "billing", "postgres"),
        "postgres"
    );

    // Central: the operator namespace holds the Jobs of every namespace, so
    // two policies named alike must not share a slot's Job. Also true when
    // the policy name is long enough to be truncated.
    let long = "a-very-long-snapshot-policy-name-that-blows-the-dns-label-budget";
    for policy in ["postgres", long] {
        let a = name(&central, "billing", policy);
        let b = name(&central, "payments", policy);
        assert_ne!(a, b, "{policy}");
        assert_ne!(a, name(&io::RepoJobSite::InNamespace, "billing", policy));
        for n in [&a, &b] {
            assert!(n.len() <= 52, "{n}");
            // Still the shape `job_tier` parses.
            assert!(n.contains("-vfy-d-"), "{n}");
        }
        // Deterministic: the slot's Job is found again by name.
        assert_eq!(a, name(&central, "billing", policy));
    }
}

#[test]
fn verify_job_name_multi_repo_gains_r6_segment_single_repo_byte_identical() {
    // #368: the <r6> segment exists ONLY for the multi-repo shape. The
    // single-repo name must stay byte-identical to the pre-feature format
    // (slot continuity: an in-flight Job must still be found by name across
    // the upgrade), so the tag is spliced BETWEEN the tier and the unix
    // slot, never appended to the single-repo form.
    let slot = DateTime::parse_from_rfc3339("2026-06-09T04:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let unix = slot.timestamp();
    assert_eq!(
        verify_job_name("pg", VerifyTierKind::Quick, slot, None, None),
        format!("pg-vfy-q-{unix}"),
        "single-repo name is the exact legacy format"
    );
    let r6 = crate::naming::repo_tag6("Repository/backups/nas");
    let multi = verify_job_name("pg", VerifyTierKind::Quick, slot, Some(&r6), None);
    assert_eq!(multi, format!("pg-vfy-q-{r6}-{unix}"));
    assert!(multi.len() <= 52);
    // Distinct repos → distinct per-slot names (concurrent Jobs coexist).
    let other = crate::naming::repo_tag6("ClusterRepository/offsite");
    assert_ne!(
        multi,
        verify_job_name("pg", VerifyTierKind::Quick, slot, Some(&other), None)
    );
    // Long policy names stay within budget with the tag present.
    let long = "a-very-long-snapshot-policy-name-that-blows-the-dns-label-budget";
    assert!(verify_job_name(long, VerifyTierKind::Deep, slot, Some(&r6), None).len() <= 52);
}

#[test]
fn verify_repo_label_is_group_prefixed() {
    // A typo'd prefix would silently break the per-repo single-flight
    // selector (same tripwire as kopiur_api's label test).
    assert!(
        VERIFY_REPO_LABEL.starts_with("kopiur.home-operations.com/"),
        "{VERIFY_REPO_LABEL} must be group-prefixed"
    );
    assert_ne!(
        VERIFY_REPO_LABEL, VERIFY_INSTANCE_LABEL,
        "repo scope must not collide with the policy scope"
    );
}

// --- seeds, names and labels ---------------------------------------------

#[test]
fn member_seeds_spread_the_slots_so_members_do_not_all_fire_at_once() {
    let spec = cron_spec("0 * * * *", Some("30m"));
    let after = jitter_after();
    let a = slot_for("uid|/pvc/data-a", &spec, after, None).expect("slot a");
    let b = slot_for("uid|/pvc/data-b", &spec, after, None).expect("slot b");
    assert_ne!(
        a, b,
        "two members must not share a jitter offset, or N quick verifies (or a \
             stampede of deep ones) fire in the same second"
    );
    // And the one-member shape keeps the bare-UID seed, so its slots are
    // byte-identical to a pre-#456 operator's.
    assert_eq!(
        slot_for("uid", &spec, after, None).expect("slot"),
        slot_for("uid", &spec, after, None).expect("slot"),
    );
}

#[test]
fn verify_job_name_gains_m6_only_when_fanning_out_and_stays_within_52() {
    let slot = DateTime::parse_from_rfc3339("2026-06-09T04:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let unix = slot.timestamp();
    let m6 = member_tag("/pvc/data-a");
    // Single-member: byte-identical legacy format (slot continuity).
    assert_eq!(
        verify_job_name("pg", VerifyTierKind::Quick, slot, None, None),
        format!("pg-vfy-q-{unix}")
    );
    assert_eq!(
        verify_job_name("pg", VerifyTierKind::Quick, slot, None, Some(&m6)),
        format!("pg-vfy-q-m{m6}-{unix}")
    );
    let r6 = crate::naming::repo_tag6("Repository/backups/nas");
    assert_eq!(
        verify_job_name("pg", VerifyTierKind::Quick, slot, Some(&r6), Some(&m6)),
        format!("pg-vfy-q-{r6}-m{m6}-{unix}")
    );
    // Sibling members never collide on a name.
    assert_ne!(
        verify_job_name("pg", VerifyTierKind::Quick, slot, Some(&r6), Some(&m6)),
        verify_job_name(
            "pg",
            VerifyTierKind::Quick,
            slot,
            Some(&r6),
            Some(&member_tag("/pvc/data-b"))
        )
    );
    // MAX is 52, NOT 63: the remaining budget is the pod-name suffix.
    let long = "a-very-long-snapshot-policy-name-that-blows-the-dns-label-budget";
    let n = verify_job_name(long, VerifyTierKind::Deep, slot, Some(&r6), Some(&m6));
    assert!(n.len() <= 52, "{n} is {} bytes", n.len());
}

#[test]
fn verify_member_label_is_group_prefixed_and_distinct() {
    assert!(VERIFY_MEMBER_LABEL.starts_with("kopiur.home-operations.com/"));
    assert_ne!(VERIFY_MEMBER_LABEL, VERIFY_REPO_LABEL);
    assert_ne!(VERIFY_MEMBER_LABEL, VERIFY_INSTANCE_LABEL);
}
