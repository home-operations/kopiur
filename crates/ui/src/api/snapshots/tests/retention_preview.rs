//! Which rows get a retention preview, and from which population.

use super::*;

/// The population is the PRUNE's — `CONFIG_LABEL`, not `spec.policyRef`.
///
/// The two disagree exactly mid-adoption: a discovered snapshot's spec
/// reference is set to the adopting policy before the operator rewrites its
/// label. `policy_of` (which the CLI and the row display correctly use)
/// answers "nightly"; the operator's own selection — a
/// `CONFIG_LABEL=nightly` LIST — has never heard of it. Counting it as a
/// competitor would let it take a keep slot from a row that really is in the
/// bucket, and give it a verdict from a set it is not in.
#[test]
fn the_population_is_the_label_the_prune_selects_on_not_the_spec_reference() {
    // spec.policyRef says `nightly`; the label still says `legacy`.
    let mid_adoption = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: adopting-1
  namespace: media
  labels: { "kopiur.home-operations.com/config": legacy }
spec:
  policyRef: { name: nightly }
status:
  phase: Succeeded
  origin: adopted
  timing: { startTime: "2026-05-24T03:00:00Z", endTime: "2026-05-24T03:05:00Z" }
  snapshot:
    kopiaSnapshotID: k-adopting
    identity: { username: kopiur, hostname: media, sourcePath: /data }
"#,
    );
    assert_eq!(
        policy_of(&mid_adoption).and_then(|p| p.name()),
        Some("nightly"),
        "sanity: the display precedence really does say nightly"
    );
    assert!(
        !selected_by_policy(&mid_adoption, "nightly"),
        "but the prune's label selector does not select it"
    );
    assert!(
        selected_by_policy(&mid_adoption, "legacy"),
        "it is still in the OLD policy's population, which is where the \
             operator will actually evaluate it"
    );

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
    let d24 = nightly_run("d24", "2026-05-24T02:00:00Z", "Succeeded");
    let peers = vec![d24.clone(), mid_adoption.clone()];
    let now = DateTime::parse_from_rfc3339("2026-05-24T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    // The plan for a row that IS selected must not count the mid-adoption
    // row as a competitor.
    let plan = view_retention_plan(&d24, "media", &policy, &peers, now).expect("a plan");
    let names: Vec<&str> = plan
        .buckets
        .iter()
        .flat_map(|b| b.candidates.iter())
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["d24"],
        "only the rows a CONFIG_LABEL=nightly LIST would return"
    );

    // And the mid-adoption row itself gets no plan and no preview under
    // `nightly` — there is no verdict to give about a set it is not in.
    assert!(
        view_retention_plan(&mid_adoption, "media", &policy, &peers, now).is_none(),
        "the subject is gated by the same rule as its peers"
    );
    assert!(view_retention_preview(&mid_adoption, &policy, &peers, now).is_none());

    // The refusal says which of the two reasons applies.
    let refusal = not_retention_governed(&mid_adoption, &policy, "media", "adopting-1");
    assert_eq!(refusal.0.status, 422);
    assert!(
        refusal.0.what.contains("does not select it"),
        "the label case must not be reported as a phase problem: {}",
        refusal.0.what
    );
    assert!(refusal.0.why.contains("config label"), "{}", refusal.0.why);
    assert!(refusal.0.fix.contains("adoption"), "{}", refusal.0.fix);
}

/// The plan is refused above the cap rather than truncated: a partial bucket
/// reports keeps and prunes that are not what the operator will do, which is
/// the one lie this endpoint exists to prevent.
#[test]
fn a_population_larger_than_the_cap_is_refused_rather_than_truncated() {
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
    let population: Vec<Arc<Snapshot>> = (1..=5u32)
        .map(|d| {
            nightly_run(
                &format!("d{d:02}"),
                &format!("2026-05-{d:02}T02:00:00Z"),
                "Succeeded",
            )
        })
        .collect();
    let subject = population[0].clone();

    assert_eq!(
        plan_candidate_count(&subject, &policy, &population),
        5,
        "counted through retention_buckets, so it is the rows that would be \
             rendered rather than the rows that were listed"
    );

    // Both sides of the boundary, on the `> cap` comparison the handler makes.
    let count = plan_candidate_count(&subject, &policy, &population);
    assert!(count <= 5, "at the cap, a plan is still assembled");
    assert!(count > 4, "one above the cap, it is refused");

    let refusal = plan_too_large(count, 4);
    assert_eq!(refusal.0.status, 422);
    assert_eq!(refusal.0.r#type, "urn:kopiur:problem:plan-too-large");
    assert!(refusal.0.what.contains('5'), "{}", refusal.0.what);
    assert!(
        refusal.0.fix.contains("KOPIUR_UI_SNAPSHOT_LIST_CAP"),
        "the remedy names the knob, and it is the SAME knob /snapshots \
             refuses on: {}",
        refusal.0.fix
    );
    assert!(
        refusal.0.fix.contains("/api/v1/snapshots?policy="),
        "and points at the route that CAN page: {}",
        refusal.0.fix
    );
    assert!(
        refusal.0.why.contains("whole"),
        "the why must say why truncation is not on offer: {}",
        refusal.0.why
    );

    // A count at or below the cap really does produce a plan.
    let plan = view_retention_plan(
        &subject,
        "media",
        &policy,
        &population,
        DateTime::parse_from_rfc3339("2026-05-24T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc),
    )
    .expect("under the cap, the plan is assembled");
    assert_eq!(plan.buckets[0].candidates.len(), 5);
}

/// A row the prune never evaluates has no plan, exactly as it has no
/// preview. Answering with a plan it does not appear in would read as
/// "your snapshot is being pruned".
#[test]
fn a_row_outside_the_gfs_population_has_no_plan() {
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
    let pending = nightly_run("running-1", "2026-05-24T02:00:00Z", "Running");
    assert!(
        view_retention_plan(
            &pending,
            "media",
            &policy,
            std::slice::from_ref(&pending),
            Utc::now()
        )
        .is_none()
    );
    let problem = not_retention_governed(&pending, &policy, "media", "running-1");
    assert_eq!(problem.0.status, 422);
    assert_eq!(
        problem.0.r#type,
        "urn:kopiur:problem:not-retention-governed"
    );
    assert!(
        problem.0.what.contains("Running"),
        "the refusal names the phase that put it outside: {}",
        problem.0.what
    );
    assert!(!problem.0.why.is_empty());
    assert!(!problem.0.fix.is_empty());
}

/// Two causes for "no policy", two remedies. A user whose snapshot has no
/// recipe and a user who may not read the recipe go to different places.
#[test]
fn the_no_policy_refusal_distinguishes_absent_from_unreadable() {
    let discovered = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: { name: found-1, namespace: media }
spec: {}
status: { phase: Discovered }
"#,
    );
    let absent = no_governing_policy(&discovered, "media", "found-1");
    assert_eq!(absent.0.status, 422);
    assert_eq!(absent.0.r#type, "urn:kopiur:problem:no-retention-policy");
    assert!(absent.0.fix.contains("policyRef"), "{}", absent.0.fix);

    let governed = nightly_run("d24", "2026-05-24T02:00:00Z", "Succeeded");
    let unreadable = no_governing_policy(&governed, "media", "d24");
    assert!(
        unreadable.0.what.contains("nightly"),
        "the refusal names the policy it could not read: {}",
        unreadable.0.what
    );
    assert!(
        unreadable.0.fix.contains("snapshotpolicies"),
        "the remedy names the grant that would fix it: {}",
        unreadable.0.fix
    );
}

/// The prune reads `spec.pin`; `status.pinned` is what kopia currently
/// holds. During an unpin the two disagree, and a preview reading status
/// would promise a keep the very next prune will not honour.
#[test]
fn an_unpinned_snapshot_is_previewed_against_the_spec_not_the_stale_status() {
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
    // spec.pin cleared, kopia not yet caught up.
    let unpinning = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: unpinning
  namespace: media
  labels: { "kopiur.home-operations.com/config": nightly }
spec:
  policyRef: { name: nightly }
  pin: false
status:
  phase: Succeeded
  origin: manual
  pinned: true
  timing: { startTime: "2026-01-01T02:00:00Z", endTime: "2026-01-01T02:00:00Z" }
  snapshot:
    kopiaSnapshotID: k-unpinning
    identity: { username: kopiur, hostname: media, sourcePath: /data }
"#,
    );
    let peers = vec![newest, unpinning.clone()];
    let preview = view_retention_preview(&unpinning, &policy, &peers, Utc::now()).unwrap();
    assert!(
        !preview.kept,
        "the prune reads spec.pin, so the preview must not report a keep status.pinned alone implies"
    );
    assert!(preview.reasons.is_empty());
}

/// A `Deleting` row keeps its `status.snapshot`, its `endTime` and its
/// config label, so a preview with no phase gate lets it claim a keep slot
/// and shift the buckets under every live row.
#[test]
fn a_row_the_prune_ignores_has_no_preview_and_claims_no_slot() {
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
    let deleting = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: going-away
  namespace: media
  labels: { "kopiur.home-operations.com/config": nightly }
spec: { policyRef: { name: nightly } }
status:
  phase: Deleting
  origin: scheduled
  timing: { startTime: "2026-05-25T02:00:00Z", endTime: "2026-05-25T02:00:00Z" }
  snapshot:
    kopiaSnapshotID: k-going-away
    identity: { username: kopiur, hostname: media, sourcePath: /data }
"#,
    );
    let live = nightly_run("d24", "2026-05-24T02:00:00Z", "Succeeded");
    let peers = vec![deleting.clone(), live.clone()];
    let now = DateTime::parse_from_rfc3339("2026-05-25T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    assert!(
        view_retention_preview(&deleting, &policy, &peers, now).is_none(),
        "a row outside the GFS population has no verdict to give"
    );
    assert!(
        view_retention_preview(&live, &policy, &peers, now)
            .unwrap()
            .kept,
        "and it must not displace the live row it is newer than"
    );
}

/// The controller falls back to `creationTimestamp` when `endTime` is
/// missing; a preview that dropped the candidate would answer `None` for a
/// snapshot the prune will happily evaluate.
#[test]
fn a_snapshot_with_no_end_time_falls_back_to_its_creation_timestamp() {
    let policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
  retention: { keepLatest: 1 }
"#,
    );
    let no_end = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: no-end
  namespace: media
  creationTimestamp: "2026-05-24T02:00:00Z"
  labels: { "kopiur.home-operations.com/config": nightly }
spec: { policyRef: { name: nightly } }
status:
  phase: Succeeded
  origin: scheduled
  snapshot:
    kopiaSnapshotID: k-no-end
    identity: { username: kopiur, hostname: media, sourcePath: /data }
"#,
    );
    let preview =
        view_retention_preview(&no_end, &policy, std::slice::from_ref(&no_end), Utc::now())
            .expect("the prune evaluates this row, so the preview must too");
    assert!(preview.kept);
    assert_eq!(preview.reasons, vec!["keepLatest slot 1"]);
}

#[test]
fn a_pinned_snapshot_is_kept_and_says_why() {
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
  pinned: true
  timing: { startTime: "2026-01-01T02:00:00Z", endTime: "2026-01-01T02:00:00Z" }
  snapshot:
    kopiaSnapshotID: k-keepme
    identity: { username: kopiur, hostname: media, sourcePath: /data }
"#,
    );
    let peers = vec![newest, old_pinned.clone()];
    let preview = view_retention_preview(&old_pinned, &policy, &peers, Utc::now()).unwrap();
    assert!(preview.kept, "a pin exempts a snapshot from GFS entirely");
    assert_eq!(
        preview.reasons,
        vec!["pinned"],
        "a pin is an exemption from bucketing, so it carries no slot"
    );
}

#[test]
fn no_retention_configured_means_no_preview_rather_than_a_confident_yes() {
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
    let snap = nightly_run("d24", "2026-05-24T02:00:00Z", "Succeeded");
    assert!(
        view_retention_preview(&snap, &policy, std::slice::from_ref(&snap), Utc::now()).is_none()
    );
}

#[test]
fn a_snapshot_with_no_manifest_has_no_retention_preview() {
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
    let pending = snapshot(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: { name: pending-1, namespace: media }
spec: { policyRef: { name: nightly } }
status: { phase: Pending }
"#,
    );
    assert!(view_retention_preview(&pending, &policy, &[], Utc::now()).is_none());
}
