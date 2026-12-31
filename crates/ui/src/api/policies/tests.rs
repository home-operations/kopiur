use super::*;
use crate::api::repository_refs::tests::{everywhere, listed, only};
use kopiur_api::testutil::from_yaml;
use kopiur_ui_model::graph::Health;

/// Every repository the fixtures name exists.
fn all_listed() -> ListedRepositories {
    everywhere(&["Repository/media/nas", "ClusterRepository/shared"])
}

fn multi_repo() -> SnapshotPolicy {
    from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: nightly, namespace: media, labels: { tier: gold } }
spec:
  repositories:
    - { kind: Repository, name: nas }
    - { kind: ClusterRepository, name: shared }
  sources: [{ pvc: { name: data } }]
  retention: { keepDaily: 7, keepMonthly: 6 }
status:
  lastSuccessfulSnapshot: "2026-09-08T02:04:00Z"
  lastVerified: "2026-09-07T04:00:00Z"
  retention: { activeSnapshotCount: 42 }
  resolved:
    identity: { username: kopiur, hostname: media, sourcePath: /data }
    sources: [{ pvc: "media/data", sourcePath: "/data" }]
  verification:
    - repository: { kind: Repository, name: nas, namespace: media }
      lastVerified: "2026-09-07T04:00:00Z"
    - repository: { kind: ClusterRepository, name: shared }
"#,
    )
}

#[test]
fn a_policy_row_names_every_repository_it_writes_into() {
    let row = view_row_of(&multi_repo(), &all_listed());
    assert_eq!(row.namespace, "media");
    assert_eq!(row.name, "nightly");
    assert_eq!(
        row.repositories,
        vec!["Repository/media/nas", "ClusterRepository/shared"]
    );
    assert!(row.multi_repo);
    assert!(!row.suspended);
    assert_eq!(
        row.last_successful_snapshot.as_deref(),
        Some("2026-09-08T02:04:00Z")
    );
    assert_eq!(row.active_snapshot_count, Some(42));
}

#[test]
fn a_single_repository_policy_is_not_multi_repo() {
    let single: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: simple, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
"#,
    );
    let row = view_row_of(&single, &all_listed());
    assert!(!row.multi_repo);
    assert_eq!(row.repositories, vec!["Repository/media/nas"]);
}

#[test]
fn verification_is_per_repository_for_a_multi_repo_policy() {
    let views = verification_view(&multi_repo());
    assert_eq!(views.len(), 2);
    assert_eq!(views[0].repository, "Repository/media/nas");
    assert_eq!(
        views[0].last_verified.as_deref(),
        Some("2026-09-07T04:00:00Z")
    );
    assert_eq!(views[1].repository, "ClusterRepository/shared");
    assert_eq!(
        views[1].last_verified, None,
        "a member that has never verified says so rather than borrowing a sibling's date"
    );
}

#[test]
fn verification_falls_back_to_the_flat_timestamp_for_a_single_repo_policy() {
    let single: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: simple, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources: [{ pvc: { name: data } }]
status: { lastVerified: "2026-09-07T04:00:00Z" }
"#,
    );
    let views = verification_view(&single);
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].repository, "Repository/media/nas");
    assert_eq!(
        views[0].last_verified.as_deref(),
        Some("2026-09-07T04:00:00Z")
    );
}

#[test]
fn sources_prefer_what_the_last_run_expanded_to() {
    assert_eq!(sources_view(&multi_repo()), vec!["/data"]);
}

#[test]
fn an_unexpanded_selector_is_shown_as_the_selector_not_as_nothing() {
    let selector: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: everything, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources:
    - pvcSelector: { labelSelector: { matchLabels: { backup: "yes" } } }
    - nfs: { server: "10.0.0.1", path: "/exports/media" }
"#,
    );
    assert_eq!(
        sources_view(&selector),
        vec!["pvcSelector(backup=yes)", "nfs://10.0.0.1/exports/media"]
    );
}

#[test]
fn a_stream_source_is_named_not_shown_as_unrecognized() {
    // `stream` (#451) arrived after this view was written; without its own
    // arm it fell through to "(unrecognized source)" on a perfectly valid policy.
    let dump: SnapshotPolicy = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotPolicy
metadata: { name: pg, namespace: media }
spec:
  repository: { kind: Repository, name: nas }
  sources:
    - stream:
        fileName: postgres.sql
        workloadExec:
          podSelector: { matchLabels: { app: postgres } }
          command: ["sh", "-ec", "pg_dumpall"]
"#,
    );
    assert_eq!(sources_view(&dump), vec!["stream/postgres.sql"]);
}

#[test]
fn the_detail_joins_schedules_and_the_ten_most_recent_runs() {
    let policy = multi_repo();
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
    let unrelated: SnapshotSchedule = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: SnapshotSchedule
metadata: { name: other-cron, namespace: media }
spec:
  policyRef: { name: weekly }
  schedule: { cron: "0 4 * * 0" }
"#,
    );
    let schedules = vec![Arc::new(by_ref), Arc::new(by_selector), Arc::new(unrelated)];

    let snapshots: Vec<Arc<Snapshot>> = (0..12)
        .map(|i| {
            Arc::new(from_yaml::<Snapshot>(&format!(
                r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: nightly-{i:02}
  namespace: media
  labels: {{ "kopiur.home-operations.com/config": nightly }}
spec: {{ policyRef: {{ name: nightly }} }}
status:
  phase: Succeeded
  timing: {{ startTime: "2026-09-{:02}T02:00:00Z" }}
"#,
                i + 1
            )))
        })
        .collect();

    let detail = view_detail(
        &policy,
        &all_listed(),
        &schedules,
        &snapshots,
        &Default::default(),
    );
    let schedule_names: Vec<&str> = detail.schedules.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        schedule_names,
        vec!["nightly-cron", "gold-cron"],
        "both a direct reference and a matching selector fire this recipe"
    );
    assert_eq!(detail.recent_snapshots.len(), 10, "capped at ten");
    assert_eq!(
        detail.recent_snapshots[0].name, "nightly-11",
        "newest first"
    );
    assert_eq!(detail.identity.as_deref(), Some("kopiur@media:/data"));
    let retention = detail.retention.expect("this recipe configures retention");
    assert_eq!(retention.keep_daily, Some(7));
    assert_eq!(retention.keep_monthly, Some(6));
    assert_eq!(retention.keep_hourly, None);
}

#[test]
fn writes_into_compares_normalized_repository_keys() {
    let policy = multi_repo();
    assert!(writes_into(&policy, "Repository/media/nas"));
    assert!(writes_into(&policy, "ClusterRepository/shared"));
    assert!(
        !writes_into(&policy, "Repository/apps/nas"),
        "a same-named repository in another namespace is a different repository"
    );
}

#[test]
fn describe_source_each_shape_and_invalid() {
    let source = |json: serde_json::Value| -> kopiur_api::snapshot_policy::Source {
        serde_json::from_value(json).expect("a Source fixture must deserialize")
    };
    let cases = [
        (serde_json::json!({ "pvc": { "name": "data" } }), "pvc/data"),
        (
            serde_json::json!({ "pvcSelector": { "labelSelector": { "matchLabels": { "backup": "yes" } } } }),
            "pvcSelector(backup=yes)",
        ),
        (
            serde_json::json!({ "nfs": { "server": "10.0.0.1", "path": "/exports" } }),
            "nfs://10.0.0.1/exports",
        ),
        (
            serde_json::json!({ "stream": { "fileName": "db.sql",
                "workloadExec": { "podSelector": { "matchLabels": { "app": "pg" } },
                                  "command": ["true"] } } }),
            "stream/db.sql",
        ),
        // Two forms set: no guessing which one was meant.
        (
            serde_json::json!({ "pvc": { "name": "data" },
                                "nfs": { "server": "10.0.0.1", "path": "/exports" } }),
            "(invalid source)",
        ),
        // None set (what a newer operator's unknown form looks like here).
        (serde_json::json!({}), "(invalid source)"),
    ];
    for (json, want) in cases {
        assert_eq!(describe_source(&source(json.clone())), want, "{json}");
    }
}

/// `problem::not_found` is the one 404 builder for policies, restores,
/// snapshots and repositories; its text is unchanged from the four copies it
/// replaced (here because this file already pins the policy 404's caller).
#[test]
fn not_found_text_for_namespaced_and_cluster_scope() {
    let snap = crate::api::problem::not_found(
        "Snapshot",
        Some("media"),
        "nightly-1",
        "It was pruned by retention, deleted, or never existed.",
        "snapshots",
    );
    assert_eq!(snap.0.status, 404);
    assert_eq!(snap.0.r#type, "urn:kopiur:problem:not-found");
    assert_eq!(
        snap.0.what,
        "There is no Snapshot called nightly-1 in namespace media."
    );
    assert_eq!(
        snap.0.why,
        "It was pruned by retention, deleted, or never existed."
    );
    assert_eq!(snap.0.fix, "reload the snapshots list");

    let repo = crate::api::problem::not_found(
        "ClusterRepository",
        None,
        "shared",
        "It was deleted, renamed, or never existed.",
        "repositories",
    );
    assert_eq!(repo.0.what, "There is no ClusterRepository called shared.");
    assert_eq!(repo.0.fix, "reload the repositories list");
}

/// #887 final review: a policy named over 63 characters is labelled with a
/// hash. Its detail page must still list a run that carries only that label
/// (no `spec.policyRef`), and must not list another policy's runs.
#[test]
fn the_detail_lists_a_long_policys_label_only_runs() {
    let long = "p".repeat(100);
    let mut policy = multi_repo();
    policy.metadata.name = Some(long.clone());
    let label = kopiur_api::naming::label_value(&long);
    let run = |name: &str, label: &str, policy_ref: Option<&str>| {
        let spec = match policy_ref {
            Some(p) => format!("{{ policyRef: {{ name: {p} }} }}"),
            None => "{}".to_string(),
        };
        Arc::new(from_yaml::<Snapshot>(&format!(
            r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: {name}
  namespace: media
  labels: {{ "kopiur.home-operations.com/config": {label} }}
spec: {spec}
status:
  phase: Succeeded
  timing: {{ startTime: "2026-09-01T02:00:00Z" }}
"#
        )))
    };
    let snapshots = vec![
        run("label-only", &label, None),
        run("with-ref", &label, Some(&long)),
        run("other-policy", "nightly", Some("nightly")),
    ];
    let detail = view_detail(&policy, &all_listed(), &[], &snapshots, &Default::default());
    let mut names: Vec<&str> = detail
        .recent_snapshots
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["label-only", "with-ref"]);
    // `SnapshotRow.policy` is an object-reference NAME for the SPA. The
    // label-only row has none to give: never the hash, never a decorated one.
    let policy_of_row = |name: &str| {
        detail
            .recent_snapshots
            .iter()
            .find(|s| s.name == name)
            .expect("listed")
            .policy
            .clone()
    };
    assert_eq!(policy_of_row("label-only"), None);
    assert_eq!(policy_of_row("with-ref"), Some(long.clone()));
}

/// A policy cannot back up into a repository that does not exist, so its row
/// must not read as healthy. One the caller may not see is no evidence.
#[test]
fn a_policy_row_names_its_missing_repositories_and_is_not_healthy() {
    let none = view_row_of(&multi_repo(), &everywhere(&[]));
    assert_eq!(
        none.missing_repositories,
        ["Repository/media/nas", "ClusterRepository/shared"]
    );
    assert_eq!(none.health, Health::Failed);

    let some = view_row_of(&multi_repo(), &everywhere(&["Repository/media/nas"]));
    assert_eq!(some.missing_repositories, ["ClusterRepository/shared"]);
    assert_eq!(some.health, Health::Degraded, "it still backs up to one");

    let unseen = listed(&["Repository/media/nas"], only("media"), only("media"));
    let row = view_row_of(&multi_repo(), &unseen);
    assert!(row.missing_repositories.is_empty());
    assert_eq!(row.not_visible_repositories, ["ClusterRepository/shared"]);
    assert_eq!(row.health, Health::Unknown, "neither failed nor healthy");
}
