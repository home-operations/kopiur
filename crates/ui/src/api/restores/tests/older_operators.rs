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
fn a_completed_restore_says_when_it_ended_and_where_it_read_from_but_no_start() {
    let r = completed("done", "2026-12-25T22:37:54Z", "k1");
    assert_eq!(
        missing_repository_source(&r),
        Some(("apps".to_string(), "app-data-manual".to_string()))
    );
    let row = restore_row(&r, Some(&source()));
    assert_eq!(
        row.start_time, None,
        "a pin is written before the slot, security and credential gates, so it \
         can be hours older than the run"
    );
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

/// Running, or a populator: a start is shown when it was recorded and not
/// otherwise, whatever the pin and the claims say.
#[test]
fn a_start_is_shown_only_when_it_was_recorded() {
    let mut r = completed("running", "2026-12-25T22:37:54Z", "k1");
    r.status.as_mut().unwrap().phase = Some(RestorePhase::Restoring);
    let row = restore_row(&r, None);
    assert_eq!((row.start_time, row.end_time), (None, None));

    r.status.as_mut().unwrap().timing = Some(kopiur_api::restore::RestoreTiming {
        start_time: Some("2026-12-25T22:38:12Z".into()),
        end_time: None,
    });
    assert_eq!(
        restore_row(&r, None).start_time.as_deref(),
        Some("2026-12-25T22:38:12Z")
    );

    let mut populator = completed("populator", "2026-12-25T22:37:54Z", "k1");
    let status = populator.status.as_mut().unwrap();
    let pin = status.resolved.clone();
    status.claims.insert(
        "data-0".into(),
        kopiur_api::RestoreClaimStatus {
            resolved: pin,
            ..Default::default()
        },
    );
    assert_eq!(restore_row(&populator, None).start_time, None);
}

/// A Snapshot in another namespace is not looked up: a `?namespace=` list never
/// reads it, and the detail must not say more than the list does.
#[test]
fn a_source_in_another_namespace_is_left_blank_everywhere() {
    let mut r = completed("cross", "2026-12-25T22:37:54Z", "k1");
    r.status
        .as_mut()
        .unwrap()
        .resolved
        .as_mut()
        .unwrap()
        .snapshot_ref
        .as_mut()
        .unwrap()
        .namespace = Some("elsewhere".into());
    assert_eq!(missing_repository_source(&r), None);
    let mut far = source();
    far.metadata.namespace = Some("elsewhere".into());
    let rows = rows(&[Arc::new(r)], &[Arc::new(far)]);
    assert_eq!(rows[0].repository, None);
}

/// A caller who may not read the source Snapshot, or a source that is gone,
/// leaves the repository blank. Any other failure is reported.
#[tokio::test]
async fn an_unreadable_source_is_blank_and_a_broken_read_is_an_error() {
    let ana = crate::auth::identity::Identity {
        user: "ana".into(),
        groups: Vec::new(),
        dropped_groups: Vec::new(),
        email: None,
        extra: Default::default(),
        source: kopiur_ui_model::identity::IdentitySource::TrustedHeaders,
    };
    let r = completed("done", "2026-12-25T22:37:54Z", "k1");
    let read = async |code: u16| {
        let client = kopiur_testkit::routed_client("apps", move |_| {
            (
                http::StatusCode::from_u16(code).unwrap(),
                serde_json::json!({
                    "kind": "Status", "apiVersion": "v1", "status": "Failure",
                    "message": "no", "reason": "Reason", "code": code,
                }),
            )
        });
        source_snapshot(&Source::Impersonated, &ana, &client, &r).await
    };
    assert!(read(403).await.expect("a refusal is tolerated").is_none());
    assert!(read(404).await.expect("gone is tolerated").is_none());
    assert!(read(500).await.is_err());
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

/// A populator with several claims has no top-level pin; each claim has its
/// own. When they all name one repository that is the restore's, and when they
/// do not there is no single answer to show.
#[test]
fn a_populators_repository_is_the_one_all_its_claims_agree_on() {
    let populator = |claims: &str, spec: &str| -> Restore {
        from_yaml(&format!(
            r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Restore
metadata: {{ name: fanout, namespace: apps }}
spec:
  source: {{ fromPolicy: {{ name: nightly }} }}
  target: {{ populator: {{}} }}
{spec}
status:
  phase: Completed
  claims: {claims}
"#
        ))
    };
    let nas = "resolved: { repository: { kind: Repository, name: nas, namespace: apps } }";
    // The same repository, its namespace left to the default.
    let short = "resolved: { repository: { kind: Repository, name: nas } }";
    let other = "resolved: { repository: { kind: ClusterRepository, name: shared } }";
    let spec = "  repository: { kind: Repository, name: from-spec }";
    for (claims, spec, want) in [
        (
            format!("{{ a: {{ {nas} }}, b: {{ {short} }} }}"),
            "",
            Some("Repository/apps/nas"),
        ),
        (format!("{{ a: {{ {nas} }}, b: {{ {other} }} }}"), "", None),
        (
            format!("{{ a: {{ {nas} }}, b: {{ {other} }} }}"),
            spec,
            None,
        ),
        (
            format!("{{ a: {{ {nas} }}, b: {{ phase: Pending }} }}"),
            "",
            None,
        ),
        (
            "{ a: { phase: Populated } }".to_string(),
            spec,
            Some("Repository/apps/from-spec"),
        ),
    ] {
        let row = restore_row(&populator(&claims, spec), None);
        assert_eq!(row.repository.as_deref(), want, "{claims} {spec}");
    }
}
