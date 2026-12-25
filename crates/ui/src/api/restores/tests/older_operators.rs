//! Restores written by an operator that recorded neither `status.timing` nor
//! `status.resolved.repository`: what the console can still say, and what it
//! must not make up.

use super::*;

/// As seen live: completed, with the pin and the terminal condition only.
fn completed(name: &str, created: &str, kopia_id: &str) -> Restore {
    from_yaml(&format!(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Restore
metadata: {{ name: {name}, namespace: apps, creationTimestamp: "{created}" }}
spec:
  source: {{ snapshotRef: {{ name: app-data-manual }} }}
  target: {{ pvc: {{ name: restored }} }}
status:
  phase: Completed
  waitStartedAt: "2026-12-25T22:37:54Z"
  resolved:
    resolution: Snapshot
    kopiaSnapshotID: {kopia_id}
    pinnedAt: "2026-12-25T22:38:10Z"
    snapshotRef: {{ name: app-data-manual, namespace: apps }}
  conditions:
    - {{ type: Ready, status: "True", reason: RestoreSucceeded, message: m, lastTransitionTime: "2026-12-25T22:38:15Z" }}
"#
    ))
}

fn source() -> Snapshot {
    from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata: { name: app-data-manual, namespace: apps }
spec: {}
status:
  phase: Succeeded
  snapshot: { kopiaSnapshotID: k1, identity: { username: app, hostname: apps } }
  resolved: { repository: { kind: Repository, name: nas } }
"#,
    )
}

#[test]
fn a_completed_restore_says_when_it_ran_and_where_it_read_from() {
    let r = completed("done", "2026-12-25T22:37:54Z", "k1");
    assert_eq!(
        missing_repository_source(&r),
        Some(("apps".to_string(), "app-data-manual".to_string()))
    );
    let row = restore_row(&r, Some(&source()));
    assert_eq!(row.start_time.as_deref(), Some("2026-12-25T22:38:10Z"));
    assert_eq!(row.end_time.as_deref(), Some("2026-12-25T22:38:15+00:00"));
    assert_eq!(row.repository.as_deref(), Some("Repository/apps/nas"));

    // The Snapshot is gone, or was recreated and holds other data.
    assert_eq!(restore_row(&r, None).repository, None);
    let other = completed("done", "2026-12-25T22:37:54Z", "k2");
    assert_eq!(restore_row(&other, Some(&source())).repository, None);
}

#[test]
fn what_the_run_recorded_wins_over_every_fallback() {
    let mut r = completed("done", "2026-12-25T22:37:54Z", "k1");
    let status = r.status.as_mut().unwrap();
    status.timing = Some(kopiur_api::restore::RestoreTiming {
        start_time: Some("2026-12-25T22:38:12Z".into()),
        end_time: Some("2026-12-25T22:38:14Z".into()),
    });
    status.resolved.as_mut().unwrap().repository = Some(RepositoryRef {
        kind: kopiur_api::common::RepositoryKind::ClusterRepository,
        name: "shared".into(),
        namespace: None,
    });
    assert_eq!(missing_repository_source(&r), None, "nothing to look up");
    let row = restore_row(&r, Some(&source()));
    assert_eq!(row.start_time.as_deref(), Some("2026-12-25T22:38:12Z"));
    assert_eq!(row.end_time.as_deref(), Some("2026-12-25T22:38:14+00:00"));
    assert_eq!(row.repository.as_deref(), Some("ClusterRepository/shared"));
}

/// A restore whose source never appeared failed without a mover: it has an end
/// and no start.
#[test]
fn a_restore_that_failed_before_it_ran_has_an_end_and_no_start() {
    let mut r = completed("failed", "2026-12-25T22:37:54Z", "k1");
    let status = r.status.as_mut().unwrap();
    status.phase = Some(RestorePhase::Failed);
    status.conditions[0].type_ = "Stalled".into();
    let row = restore_row(&r, None);
    assert_eq!(row.start_time, None);
    assert_eq!(row.end_time.as_deref(), Some("2026-12-25T22:38:15+00:00"));
}

/// A pin with no `snapshotRef` was written by the mover when it finished, so it
/// says nothing about when the run began.
#[test]
fn a_pin_the_mover_wrote_is_not_a_start_time() {
    let mut r = completed("done", "2026-12-25T22:37:54Z", "k1");
    r.status
        .as_mut()
        .unwrap()
        .resolved
        .as_mut()
        .unwrap()
        .snapshot_ref = None;
    assert_eq!(restore_row(&r, None).start_time, None);
}

#[test]
fn restores_are_listed_newest_first() {
    let at = |name: &str, created: &str| Arc::new(completed(name, created, "k1"));
    let all = [
        at("a-old", "2026-12-01T00:00:00Z"),
        at("c-new", "2026-12-25T00:00:00Z"),
        at("z-mid", "2026-12-10T00:00:00Z"),
        at("b-new", "2026-12-25T00:00:00Z"),
    ];
    let rows = rows(&all, &[Arc::new(source())]);
    let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["b-new", "c-new", "z-mid", "a-old"]);
    assert!(
        rows.iter()
            .all(|r| r.repository.as_deref() == Some("Repository/apps/nas"))
    );
}
