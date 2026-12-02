//! The GFS retention plan: per-source buckets, pruning and pin exemptions.

use super::*;

#[test]
fn a_single_source_policy_previews_one_flat_gfs_bucket() {
    let policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
  retention: { keepDaily: 2 }
"#,
    );
    let d24 = nightly_run("d24", "2026-05-24T02:00:00Z", "Succeeded");
    let d23 = nightly_run("d23", "2026-05-23T02:00:00Z", "Succeeded");
    let d22 = nightly_run("d22", "2026-05-22T02:00:00Z", "Succeeded");
    let peers = vec![d24.clone(), d23.clone(), d22.clone()];
    let now = DateTime::parse_from_rfc3339("2026-05-24T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    let kept = view_retention_preview(&d24, &policy, &peers, now).expect("a preview exists");
    assert!(kept.kept);
    assert_eq!(
        kept.reasons,
        vec!["keepDaily slot 1"],
        "the newest of two kept days is slot 1 — the slot is how close it is to ageing out"
    );
    assert!(kept.computed_at.starts_with("2026-05-24T12:00:00"));

    let pruned = view_retention_preview(&d22, &policy, &peers, now).unwrap();
    assert!(
        !pruned.kept,
        "the third-newest day falls outside keepDaily: 2"
    );
    assert!(pruned.reasons.is_empty());
}

/// A fan-out child, as a `pvcSelector` policy actually mints one: the
/// `spec.source` pin is what puts it in its OWN GFS bucket.
fn fanout_run(pvc: &str, day: u32) -> Arc<Snapshot> {
    snapshot(&format!(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: nightly-{pvc}-{day:02}
  namespace: media
  labels:
    "kopiur.home-operations.com/config": nightly
    "kopiur.home-operations.com/origin": scheduled
spec:
  policyRef: {{ name: nightly }}
  source:
    sourceIndex: 0
    target:
      pvc: {{ namespace: media, name: {pvc} }}
status:
  phase: Succeeded
  origin: scheduled
  timing:
    startTime: "2026-05-{day:02}T02:00:00Z"
    endTime: "2026-05-{day:02}T02:05:00Z"
  snapshot:
    kopiaSnapshotID: k-{pvc}-{day:02}
    identity: {{ username: kopiur, hostname: media, sourcePath: /data }}
"#
    ))
}

/// The A-C2 regression guard, and the #346 shape one level up.
///
/// Seven PVCs backed up for seven days under `keepDaily: 7` is 49 protected
/// restore points: the controller buckets GFS PER SOURCE, so each volume
/// keeps its own seven days. A preview that ran one flat `select_kept` over
/// the whole policy's children found seven keepers and reported the other
/// **42 live, protected snapshots as `kept: false`** — telling the user
/// their backups were about to be deleted when nothing of the kind was
/// happening.
#[test]
fn a_fanout_policy_keeps_every_source_its_own_days() {
    let policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources:
    - pvcSelector: { labelSelector: { matchLabels: { backup: "yes" } } }
  retention: { keepDaily: 7 }
"#,
    );
    let pvcs = [
        "data-0", "data-1", "data-2", "data-3", "data-4", "data-5", "data-6",
    ];
    let days = [18, 19, 20, 21, 22, 23, 24];
    let population: Vec<Arc<Snapshot>> = pvcs
        .iter()
        .flat_map(|pvc| days.iter().map(move |d| fanout_run(pvc, *d)))
        .collect();
    assert_eq!(population.len(), 49);

    let now = DateTime::parse_from_rfc3339("2026-05-24T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    let doomed: Vec<&str> = population
        .iter()
        .filter(|s| {
            !view_retention_preview(s, &policy, &population, now)
                .expect("every succeeded child is previewable")
                .kept
        })
        .map(|s| s.metadata.name.as_deref().unwrap_or_default())
        .collect();
    assert!(
        doomed.is_empty(),
        "all 49 are inside keepDaily: 7 per source; these were reported as doomed: {doomed:?}"
    );

    // …and the eighth day of ONE volume still falls out of that volume's
    // window, so the bucketing is per-source rather than simply disabled.
    let mut with_older = population.clone();
    let older = fanout_run("data-0", 17);
    with_older.push(older.clone());
    let preview = view_retention_preview(&older, &policy, &with_older, now).unwrap();
    assert!(
        !preview.kept,
        "the eighth day of data-0 is outside its own keepDaily: 7"
    );
    // The other volumes are untouched by data-0 having an extra day.
    let sibling = &population[7]; // data-1's oldest
    assert!(
        view_retention_preview(sibling, &policy, &with_older, now)
            .unwrap()
            .kept,
        "one source's extra day must not evict another source's"
    );
}

/// The plan groups the way the prune groups: seven PVCs are seven buckets,
/// and the snapshot asked about appears in exactly one of them.
///
/// A plan that flattened the population would show every restore point
/// competing with every other, which is the #346 lie one screen up: 42 of
/// these 49 would read as "will be pruned".
#[test]
fn a_fanout_plan_is_one_bucket_per_source_and_the_subject_sits_in_exactly_one() {
    let policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources:
    - pvcSelector: { labelSelector: { matchLabels: { backup: "yes" } } }
  retention: { keepDaily: 7 }
"#,
    );
    let pvcs = [
        "data-0", "data-1", "data-2", "data-3", "data-4", "data-5", "data-6",
    ];
    let days = [18, 19, 20, 21, 22, 23, 24];
    let population: Vec<Arc<Snapshot>> = pvcs
        .iter()
        .flat_map(|pvc| days.iter().map(move |d| fanout_run(pvc, *d)))
        .collect();
    let now = DateTime::parse_from_rfc3339("2026-05-24T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    let subject = &population[0]; // data-0, day 18
    let plan = view_retention_plan(subject, "media", &policy, &population, now)
        .expect("a succeeded child of the policy has a plan");

    assert_eq!(
        plan.buckets.len(),
        7,
        "one bucket per backup source, exactly as the prune splits them: {:?}",
        plan.buckets.iter().map(|b| &b.key).collect::<Vec<_>>()
    );
    assert!(!plan.unbounded, "the policy configures keepDaily");
    assert_eq!(plan.policy.name, "nightly");
    assert_eq!(plan.policy.namespace, "media");

    let subject_rows: Vec<&RetentionCandidate> = plan
        .buckets
        .iter()
        .flat_map(|b| b.candidates.iter())
        .filter(|c| c.subject)
        .collect();
    assert_eq!(
        subject_rows.len(),
        1,
        "the snapshot asked about competes in one bucket and appears in one row"
    );
    assert_eq!(subject_rows[0].name, subject.metadata.name.clone().unwrap());
    assert_eq!(subject_rows[0].namespace, "media");

    // Every bucket holds that source's seven days, all kept, newest first.
    for bucket in &plan.buckets {
        assert_eq!(bucket.candidates.len(), 7, "bucket {}", bucket.key);
        assert!(
            bucket.candidates.iter().all(|c| c.kept),
            "keepDaily: 7 keeps all seven days of each source: {}",
            bucket.key
        );
        let times: Vec<&str> = bucket
            .candidates
            .iter()
            .map(|c| c.end_time.as_str())
            .collect();
        let mut newest_first = times.clone();
        newest_first.sort_by(|a, b| b.cmp(a));
        assert_eq!(times, newest_first, "candidates are newest-first");
        assert_eq!(
            bucket.candidates[0].rules,
            vec!["keepDaily slot 1"],
            "the newest of a bucket occupies its rule's first slot"
        );
        assert_eq!(bucket.candidates[6].rules, vec!["keepDaily slot 7"]);
    }
}

/// The row that falls out of its own source's window is reported pruned —
/// with no rules — while its siblings are untouched.
#[test]
fn a_plan_marks_the_row_past_the_window_as_pruned_with_no_rules() {
    let policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
  retention: { keepDaily: 2 }
"#,
    );
    let d24 = nightly_run("d24", "2026-05-24T02:00:00Z", "Succeeded");
    let d23 = nightly_run("d23", "2026-05-23T02:00:00Z", "Succeeded");
    let d22 = nightly_run("d22", "2026-05-22T02:00:00Z", "Succeeded");
    let peers = vec![d24.clone(), d23, d22];
    let now = DateTime::parse_from_rfc3339("2026-05-24T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    let plan = view_retention_plan(&d24, "media", &policy, &peers, now).expect("a plan");
    assert_eq!(plan.buckets.len(), 1, "one source, one bucket");
    let candidates = &plan.buckets[0].candidates;
    assert_eq!(
        candidates
            .iter()
            .map(|c| (c.name.as_str(), c.kept, c.rules.clone()))
            .collect::<Vec<_>>(),
        vec![
            ("d24", true, vec!["keepDaily slot 1".to_string()]),
            ("d23", true, vec!["keepDaily slot 2".to_string()]),
            ("d22", false, Vec::new()),
        ],
        "the third-newest day falls outside keepDaily: 2 and carries no rule"
    );
    assert!(candidates.iter().all(|c| !c.pinned));
    assert!(plan.computed_at.starts_with("2026-05-24T12:00:00"));
}

/// A policy with no retention prunes nothing, so every candidate is kept and
/// `unbounded` says why. Running an empty `Retention` through the selection
/// kernel would literally answer "delete all of them", which is the exact
/// inversion this branch exists to prevent.
#[test]
fn a_policy_with_no_retention_keeps_everything_and_says_it_is_unbounded() {
    let policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
"#,
    );
    let d24 = nightly_run("d24", "2026-05-24T02:00:00Z", "Succeeded");
    let d22 = nightly_run("d22", "2026-05-22T02:00:00Z", "Succeeded");
    let peers = vec![d24.clone(), d22];
    let plan = view_retention_plan(&d24, "media", &policy, &peers, Utc::now())
        .expect("an unbounded policy still has a population to show");

    assert!(plan.unbounded);
    let candidates = &plan.buckets[0].candidates;
    assert_eq!(candidates.len(), 2);
    assert!(
        candidates.iter().all(|c| c.kept && c.rules.is_empty()),
        "nothing is pruned by a policy that configures no retention, and no \
             rule holds anything: {candidates:?}"
    );
}

/// A pinned row is kept with `pinned` alone, and — crucially — its exemption
/// does not consume a slot its unpinned competitors would have had.
#[test]
fn a_plan_reports_a_pin_as_an_exemption_not_as_a_slot() {
    let policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
  retention: { keepDaily: 1 }
"#,
    );
    let newest = nightly_run("d24", "2026-05-24T02:00:00Z", "Succeeded");
    let old_pinned = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: keepme
  namespace: media
  labels: { "kopiur.home-operations.com/config": nightly }
spec: { policyRef: { name: nightly }, pin: true }
status:
  phase: Succeeded
  origin: manual
  timing: { startTime: "2026-01-01T02:00:00Z", endTime: "2026-01-01T02:00:00Z" }
  snapshot:
    kopiaSnapshotID: k-keepme
    identity: { username: kopiur, hostname: media, sourcePath: /data }
"#,
    );
    let peers = vec![newest.clone(), old_pinned];
    let plan = view_retention_plan(&newest, "media", &policy, &peers, Utc::now()).unwrap();
    let candidates = &plan.buckets[0].candidates;

    // The OLD pinned row: no rule would have kept it, so the pin is doing
    // all the work and is the whole reason.
    let pinned = candidates.iter().find(|c| c.name == "keepme").unwrap();
    assert!(pinned.pinned);
    assert!(pinned.kept);
    assert_eq!(pinned.rules, vec!["pinned"]);

    let newest_row = candidates.iter().find(|c| c.name == "d24").unwrap();
    assert_eq!(
        newest_row.rules,
        vec!["keepDaily slot 1"],
        "a pin does not exempt its holder from the counterfactual, so the \
             slot numbers are the ones the prune's own walk produces"
    );
}

/// A pinned row that a rule would ALSO have kept reports BOTH — which is
/// the useful answer, because it says unpinning would not lose it.
///
/// The sibling test above only covers a pin doing all the work (an old row
/// no rule keeps), so this is the case the wire doc's "a pin does not mean
/// exactly one entry" is actually about.
#[test]
fn a_pin_that_a_rule_would_also_have_kept_reports_both_reasons() {
    let policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
  retention: { keepDaily: 2 }
"#,
    );
    // The NEWEST row is the pinned one, so keepDaily would hold it anyway.
    let newest_pinned = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: pinned-newest
  namespace: media
  labels: { "kopiur.home-operations.com/config": nightly }
spec: { policyRef: { name: nightly }, pin: true }
status:
  phase: Succeeded
  origin: manual
  timing: { startTime: "2026-05-25T02:00:00Z", endTime: "2026-05-25T02:00:00Z" }
  snapshot:
    kopiaSnapshotID: k-pinned-newest
    identity: { username: kopiur, hostname: media, sourcePath: /data }
"#,
    );
    let d24 = nightly_run("d24", "2026-05-24T02:00:00Z", "Succeeded");
    let peers = vec![newest_pinned.clone(), d24];
    let plan =
        view_retention_plan(&newest_pinned, "media", &policy, &peers, Utc::now()).expect("a plan");
    let row = plan.buckets[0]
        .candidates
        .iter()
        .find(|c| c.name == "pinned-newest")
        .unwrap();

    assert!(row.pinned);
    assert!(row.kept);
    assert_eq!(
        row.rules,
        vec!["pinned", "keepDaily slot 1"],
        "the pin comes first and carries no slot; the rule that would ALSO \
             have kept it comes after, with its slot"
    );

    // And the preview, which shares the function, says exactly the same.
    let preview = view_retention_preview(&newest_pinned, &policy, &peers, Utc::now()).unwrap();
    assert_eq!(preview.reasons, row.rules);
}
