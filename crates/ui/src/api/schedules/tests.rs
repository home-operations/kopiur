use super::*;
use kopiur_api::testutil::from_yaml;

#[test]
fn a_schedule_row_shows_the_cron_as_written_and_both_fire_times() {
    let s: SnapshotSchedule = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: { name: nightly-cron, namespace: media }
spec:
  policyRef: { name: nightly }
  schedule: { cron: "H 2 * * *", timezone: "Europe/Berlin" }
status:
  lastSchedule: { at: "2026-09-08T02:17:00Z", snapshotRef: { name: nightly-20260908 } }
  nextSchedule: { at: "2026-09-09T02:17:00Z" }
  consecutiveFailures: 1
"#,
    );
    let row = schedule_row(&s);
    assert_eq!(row.namespace, "media");
    assert_eq!(row.name, "nightly-cron");
    assert_eq!(row.policy.as_deref(), Some("nightly"));
    assert_eq!(row.policy_selector, None);
    assert_eq!(
        row.cron, "H 2 * * *",
        "the jitter token stays as the user wrote it"
    );
    assert_eq!(row.timezone.as_deref(), Some("Europe/Berlin"));
    assert!(!row.suspended);
    assert_eq!(row.last_fire.as_deref(), Some("2026-09-08T02:17:00Z"));
    assert_eq!(row.next_fire.as_deref(), Some("2026-09-09T02:17:00Z"));
    assert_eq!(row.last_snapshot.as_deref(), Some("nightly-20260908"));
    assert_eq!(row.consecutive_failures, 1);
}

#[test]
fn a_schedule_row_is_dated_by_when_it_went_wrong() {
    let s: SnapshotSchedule = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: { name: nightly-cron, namespace: media }
spec:
  policyRef: { name: nightly }
  schedule: { cron: "H 2 * * *" }
status:
  lastSchedule: { at: "2026-09-08T02:17:00Z" }
  conditions:
    - { type: Ready, status: "False", reason: Failed, message: broke, lastTransitionTime: "2026-09-08T04:00:00Z" }
"#,
    );
    assert_eq!(
        schedule_row(&s).failing_since.as_deref(),
        Some("2026-09-08T04:00:00+00:00")
    );
    let ready: SnapshotSchedule = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: { name: nightly-cron, namespace: media }
spec:
  policyRef: { name: nightly }
  schedule: { cron: "H 2 * * *" }
status:
  lastSchedule: { at: "2026-09-08T02:17:00Z" }
"#,
    );
    assert_eq!(schedule_row(&ready).failing_since, None);
}

#[test]
fn a_selector_schedule_renders_its_selector_and_no_policy_name() {
    let s: SnapshotSchedule = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: { name: gold-cron, namespace: media }
spec:
  policySelector: { matchLabels: { tier: gold } }
  schedule: { cron: "0 3 * * *", suspend: true }
"#,
    );
    let row = schedule_row(&s);
    assert_eq!(row.policy, None);
    assert_eq!(row.policy_selector.as_deref(), Some("tier=gold"));
    assert!(row.suspended, "suspension lives on spec.schedule");
    assert_eq!(row.consecutive_failures, 0);
}

#[test]
fn fires_policy_matches_by_reference_and_by_labels_within_one_namespace() {
    let gold: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media, labels: { tier: gold, app: media } }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
"#,
    );
    let silver: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: weekly, namespace: media, labels: { tier: silver } }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
"#,
    );
    let elsewhere: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: apps, labels: { tier: gold } }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
"#,
    );

    let by_ref: SnapshotSchedule = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: { name: nightly-cron, namespace: media }
spec:
  policyRef: { name: nightly }
  schedule: { cron: "0 2 * * *" }
"#,
    );
    let by_selector: SnapshotSchedule = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: { name: gold-cron, namespace: media }
spec:
  policySelector: { matchLabels: { tier: gold } }
  schedule: { cron: "0 3 * * *" }
"#,
    );

    assert!(fires_policy(&by_ref, &gold));
    assert!(!fires_policy(&by_ref, &silver));
    assert!(
        !fires_policy(&by_ref, &elsewhere),
        "a schedule cannot fire a policy in another namespace"
    );
    assert!(fires_policy(&by_selector, &gold));
    assert!(!fires_policy(&by_selector, &silver));
    assert!(!fires_policy(&by_selector, &elsewhere));
}

#[test]
fn an_empty_selector_fires_every_policy_in_its_namespace() {
    // `matchLabels: {}` is the "select everything" selector Kubernetes
    // semantics give it, and the display must agree.
    let everything: SnapshotSchedule = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: { name: all-cron, namespace: media }
spec:
  policySelector: {}
  schedule: { cron: "0 1 * * *" }
"#,
    );
    let unlabelled: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: plain, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
"#,
    );
    assert!(fires_policy(&everything, &unlabelled));
}

#[test]
fn a_match_expressions_selector_is_evaluated_not_approximated() {
    // The regression guard for the `matchLabels`-only version: with no
    // `matchLabels` at all, it saw an empty constraint and reported that
    // this schedule fires EVERY policy in the namespace.
    let expressions_only: SnapshotSchedule = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: { name: gold-only-cron, namespace: media }
spec:
  policySelector:
    matchExpressions:
      - { key: tier, operator: In, values: [gold] }
  schedule: { cron: "0 3 * * *" }
"#,
    );
    let gold: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media, labels: { tier: gold } }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
"#,
    );
    let silver: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: weekly, namespace: media, labels: { tier: silver } }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
"#,
    );
    let unlabelled: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: plain, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
"#,
    );

    assert!(fires_policy(&expressions_only, &gold));
    assert!(!fires_policy(&expressions_only, &silver));
    assert!(
        !fires_policy(&expressions_only, &unlabelled),
        "an expression-only selector constrains; it does not select everything"
    );
}

#[test]
fn a_schedule_that_names_neither_fires_nothing() {
    let neither: SnapshotSchedule = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: { name: broken, namespace: media }
spec:
  schedule: { cron: "0 1 * * *" }
"#,
    );
    let policy: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: plain, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
"#,
    );
    assert!(!fires_policy(&neither, &policy));
}
