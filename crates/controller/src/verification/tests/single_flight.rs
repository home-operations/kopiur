use super::*;

// --- single-flight across an upgrade -------------------------------------

fn verify_job(name: &str, member_tag: Option<&str>) -> Job {
    let mut labels = BTreeMap::new();
    labels.insert(COMPONENT_LABEL.to_string(), VERIFY_COMPONENT.to_string());
    labels.insert(VERIFY_INSTANCE_LABEL.to_string(), "pg".to_string());
    if let Some(m6) = member_tag {
        labels.insert(VERIFY_MEMBER_LABEL.to_string(), m6.to_string());
    }
    Job {
        metadata: kube::core::ObjectMeta {
            name: Some(name.to_string()),
            labels: Some(labels),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn the_flight_selector_never_narrows_by_member() {
    // THE invariant of the upgrade guard, asserted rather than left to a
    // reviewer noticing a one-line change. Putting VERIFY_MEMBER_LABEL in
    // the LIST makes a Job minted by an older operator (which carries
    // neither the member nor the repo label) invisible, and the reconciler
    // then spawns one fresh Job per member beside it — for the deep tier,
    // N+1 concurrent scratch restores. A regression here is silent.
    for repo6 in [None, Some("abc123")] {
        let selector = verify_flight_selector("pg", repo6);
        assert!(
            !selector.contains(VERIFY_MEMBER_LABEL),
            "the single-flight LIST must never narrow by member: {selector}"
        );
        assert!(selector.contains(&format!("{COMPONENT_LABEL}={VERIFY_COMPONENT}")));
        assert!(selector.contains(&format!("{VERIFY_INSTANCE_LABEL}=pg")));
    }
    // The repository scope IS part of the LIST (repo A's verify must not
    // block repo B's), and absent for the single-repo shape so in-flight
    // Jobs from operators predating that label still match.
    assert!(
        verify_flight_selector("pg", Some("abc123"))
            .contains(&format!("{VERIFY_REPO_LABEL}=abc123"))
    );
    assert!(!verify_flight_selector("pg", None).contains(VERIFY_REPO_LABEL));
}

#[test]
fn job_tier_reads_the_tier_off_every_name_shape_verify_job_name_produces() {
    let slot = DateTime::parse_from_rfc3339("2026-06-09T04:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let r6 = crate::naming::repo_tag6("Repository/backups/nas");
    let m6 = member_tag("/pvc/data-a");
    for (repo, member) in [
        (None, None),
        (None, Some(m6.as_str())),
        (Some(r6.as_str()), None),
        (Some(r6.as_str()), Some(m6.as_str())),
    ] {
        for tier in [VerifyTierKind::Quick, VerifyTierKind::Deep] {
            // A policy name that itself contains the marker: the LAST
            // occurrence is the authoritative one.
            for policy in ["pg", "app-vfy-q-1"] {
                let name = verify_job_name(policy, tier, slot, repo, member);
                assert_eq!(
                    job_tier(&verify_job(&name, member)),
                    Some(tier),
                    "could not read the tier off {name}"
                );
            }
        }
    }
    // An unreadable name is "cannot tell", which must block (there is no
    // tier label to add retroactively).
    assert_eq!(job_tier(&verify_job("hand-renamed", None)), None);
    assert!(job_blocks_cell(
        &verify_job("hand-renamed", Some("m1")),
        VerifyTierKind::Deep,
        Some("m2")
    ));
}

#[test]
fn a_legacy_unlabelled_verify_job_blocks_every_cell() {
    // THE upgrade hazard. An in-flight Job minted by an operator predating
    // the member label carries neither VERIFY_MEMBER_LABEL nor
    // VERIFY_REPO_LABEL. It is found because the LIST does not narrow by
    // member, and it must hold every cell's slot.
    let legacy = verify_job("pg-vfy-d-1780000000", None);
    for tier in [VerifyTierKind::Quick, VerifyTierKind::Deep] {
        for member in [None, Some("m1"), Some("m2")] {
            assert!(
                job_blocks_cell(&legacy, tier, member),
                "legacy Job must block {tier:?}/{member:?}"
            );
        }
    }
}

#[test]
fn quick_members_run_concurrently_while_deep_members_run_one_at_a_time() {
    let quick_m1 = verify_job("pg-vfy-q-m111111-1780000000", Some("m111111"));
    let deep_m1 = verify_job("pg-vfy-d-m111111-1780000000", Some("m111111"));

    // Quick is per-member.
    assert!(job_blocks_cell(
        &quick_m1,
        VerifyTierKind::Quick,
        Some("m111111")
    ));
    assert!(
        !job_blocks_cell(&quick_m1, VerifyTierKind::Quick, Some("m222222")),
        "sibling quick members are independent short reads and run concurrently"
    );
    assert!(
        job_blocks_cell(&quick_m1, VerifyTierKind::Quick, None),
        "while NOT fanning out, any labelled Job holds the slot"
    );

    // Deep is sequential across members — but ONLY against other deep
    // Jobs. Blocking it on an unrelated member's quick run starves the
    // drill on a wide policy (the odds some quick Job is live at deep-due
    // time scale with N, and a held deep suppresses that member's quick
    // too, since due_tier prefers deep).
    assert!(job_blocks_cell(
        &deep_m1,
        VerifyTierKind::Deep,
        Some("m222222")
    ));
    assert!(job_blocks_cell(
        &deep_m1,
        VerifyTierKind::Deep,
        Some("m111111")
    ));
    assert!(
        !job_blocks_cell(&quick_m1, VerifyTierKind::Deep, Some("m222222")),
        "an unrelated member's QUICK Job must not defer the deep drill"
    );
    assert!(
        !job_blocks_cell(&deep_m1, VerifyTierKind::Quick, Some("m222222")),
        "and a deep drill must not block a sibling's quick verify either"
    );
}
