//! Work held by its repository: a hold recorded in status is believed only
//! while the repository itself, as it is now, bears it out.

use super::*;

const OLD: i64 = 90 * 24 * 60;
const HOUR: std::time::Duration = std::time::Duration::from_secs(3600);

fn hour() -> chrono::Duration {
    chrono::Duration::hours(1)
}

fn suspended() -> RepositoryNow {
    RepositoryNow {
        suspended: true,
        not_ready_since: None,
    }
}

fn available() -> RepositoryNow {
    RepositoryNow {
        suspended: false,
        not_ready_since: None,
    }
}

/// `Ready=False` with `reason`, dating from the object's creation.
fn ready_false(reason: &str) -> serde_json::Value {
    let mut ready = condition("Ready", "False", reason, "held");
    ready["lastTransitionTime"] = ago(OLD).into();
    ready
}

fn unclaimed() -> serde_json::Value {
    condition(
        kopiur_api::consts::AWAITING_CLAIM_CONDITION,
        "True",
        "AwaitingPvcDataSourceRef",
        "no PVC",
    )
}

/// The exemption needs a phase before launch AND a repository suspended right
/// now: `Ready` keeps the reason after an unsuspend, a launch or an error.
#[test]
fn a_recorded_suspension_is_believed_only_before_launch_and_while_it_lasts() {
    let overdue = Some(StuckKind::Overdue);
    let (on, off) = (suspended(), available());
    for (phase, repository, expected) in [
        ("Pending", Some(&on), None),
        ("Pending", Some(&off), overdue.clone()),
        // Unreadable or unresolvable.
        ("Pending", None, overdue.clone()),
        // Launched since, and hung.
        ("Running", Some(&on), overdue.clone()),
        ("Running", Some(&off), overdue.clone()),
    ] {
        let s = snap_at(phase, OLD, vec![ready_false("RepositorySuspended")]);
        assert_eq!(
            snapshot_stuck(&s, repository, now(), hour()),
            expected,
            "Snapshot {phase} {repository:?}"
        );
        let phase = if phase == "Running" {
            "Restoring"
        } else {
            phase
        };
        // With and without a stale `AwaitingClaim=True`: a PVC may have claimed
        // the Restore while it was held.
        for extra in [vec![], vec![unclaimed()]] {
            let mut conditions = vec![ready_false("RepositorySuspended")];
            conditions.extend(extra);
            let r = restore_at(phase, OLD, conditions);
            assert_eq!(
                restore_stuck(&r, repository, now(), hour()),
                expected,
                "Restore {phase} {repository:?}"
            );
        }
    }
}

/// A PVC that claims a populator during an outage leaves `AwaitingClaim=True`
/// in place, so an outage is timed rather than ignored.
#[test]
fn an_unclaimed_populator_in_an_outage_is_aged_from_the_outage() {
    let r = restore_at(
        "Pending",
        OLD,
        vec![unclaimed(), ready_false("RepositoryNotReady")],
    );
    let out_for = |minutes: i64| RepositoryNow {
        suspended: false,
        not_ready_since: Some(now() - chrono::Duration::minutes(minutes)),
    };
    for (minutes, expected) in [(5, None), (60, None), (61, Some(StuckKind::Overdue))] {
        assert_eq!(
            restore_stuck(&r, Some(&out_for(minutes)), now(), hour()),
            expected,
            "{minutes} minutes into the outage"
        );
    }
    // Nothing dates the outage: report it rather than stay silent.
    assert_eq!(
        restore_stuck(&r, None, now(), hour()),
        Some(StuckKind::Overdue)
    );
}

fn policy(name: &str, repository: serde_json::Value) -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": "media" },
        "spec": { "repository": repository, "sources": [{ "pvc": { "name": "data" } }] },
    }))
    .expect("policy fixture")
}

fn held_snapshot(policy: &str) -> Snapshot {
    let mut s = snap_at("Pending", OLD, vec![ready_false("RepositorySuspended")]);
    s.spec.policy_ref = Some(kopiur_api::common::PolicyRef {
        name: policy.into(),
        namespace: None,
    });
    s
}

fn held_restore(source: serde_json::Value) -> Restore {
    let mut r = restore_at("Pending", OLD, vec![ready_false("RepositorySuspended")]);
    r.spec.source = serde_json::from_value(source).expect("source fixture");
    r
}

/// The repository as the apiserver serves it.
fn repository_object(kind: &str, name: &str, suspend: bool) -> serde_json::Value {
    let mut metadata = serde_json::json!({ "name": name });
    if kind == "Repository" {
        metadata["namespace"] = "media".into();
    }
    serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": kind,
        "metadata": metadata,
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "creds", "key": "KOPIA_PASSWORD" } },
            "allowedNamespaces": { "all": true },
            "suspend": suspend,
        },
    })
}

fn ctx(client: kube::Client) -> OpsCtx {
    OpsCtx {
        client,
        namespace: "media".to_string(),
        scope: Scope::All,
        field_manager: "kopiur-test".to_string(),
    }
}

/// The lookup end to end: references resolve through the listed policies,
/// each repository is read once, and one that cannot be read exempts nothing.
#[tokio::test]
async fn each_holding_repository_is_read_once_and_a_refused_read_exempts_nothing() {
    let nas = serde_json::json!({ "name": "nas" });
    let shared = serde_json::json!({ "kind": "ClusterRepository", "name": "shared" });
    let from_nas = serde_json::json!({ "fromPolicy": { "name": "on-nas" } });
    let mut w = work(
        vec![
            held_snapshot("on-nas"),
            held_snapshot("on-shared"),
            held_snapshot("not-listed"),
        ],
        vec![held_restore(from_nas)],
    );
    w.policies = vec![policy("on-nas", nas), policy("on-shared", shared)];
    let log = crate::testutil::RequestLog::default();
    let client = crate::testutil::mock_client(log.clone(), |_method, path| {
        if path.ends_with("/repositories/nas") {
            let nas = repository_object("Repository", "nas", true);
            (http::StatusCode::OK, nas)
        } else {
            crate::testutil::forbidden_status("clusterrepositories is forbidden")
        }
    });
    read_holders(&ctx(client), &mut w, &[], HOUR, now()).await;

    let base = "GET /apis/kopiur.home-operations.com/v1alpha1";
    assert_eq!(
        log.lock().unwrap().as_slice(),
        [
            format!("{base}/clusterrepositories/shared"),
            format!("{base}/namespaces/media/repositories/nas"),
        ]
    );
    let (_, objects) = stuck(&w, HOUR, now());
    assert_eq!(
        objects.len(),
        2,
        "only the two on `nas` are exempt: {objects:?}"
    );
}

/// A repository this run already listed is not read again, and work nothing
/// holds, or that would not be reported anyway, costs no request at all.
#[tokio::test]
async fn a_listed_repository_is_reused_and_decided_work_reads_nothing() {
    let log = crate::testutil::RequestLog::default();
    let refused = |_: &http::Method, _: &str| crate::testutil::forbidden_status("refused");
    let ctx = ctx(crate::testutil::mock_client(log.clone(), refused));

    let mut held = work(vec![held_snapshot("on-nas")], vec![]);
    held.policies = vec![policy("on-nas", serde_json::json!({ "name": "nas" }))];
    let listed = [repo_connected(ready_status(), 3, true)];
    read_holders(&ctx, &mut held, &listed, HOUR, now()).await;
    let outcome = check_stuck(&held, HOUR, now());
    assert!(matches!(outcome, Outcome::Pass), "{outcome:?}");

    // Not held, held but not overdue, and launched since: the repository could
    // not change any of these verdicts.
    let reason = || vec![ready_false("RepositorySuspended")];
    let mut undecided = work(
        vec![
            snap_at("Pending", OLD, vec![]),
            snap_at("Pending", 5, reason()),
            snap_at("Running", OLD, reason()),
        ],
        vec![],
    );
    read_holders(&ctx, &mut undecided, &[], HOUR, now()).await;
    assert!(undecided.repositories.is_empty());
    assert!(log.lock().unwrap().is_empty());
}

/// How each shape of `Restore` names its repository.
#[test]
fn a_restore_resolves_its_repository_the_way_the_controller_does() {
    let mut w = work(vec![], vec![]);
    w.policies = vec![policy("on-nas", serde_json::json!({ "name": "nas" }))];
    let mut pinned = snap_at("Succeeded", OLD, vec![]);
    pinned.spec.repository = serde_json::from_value(serde_json::json!({ "name": "pinned" })).ok();
    w.snapshots = vec![pinned];
    let key = |r: &Restore| restore_repository_key(&w, r);

    let from_policy =
        |name: &str| held_restore(serde_json::json!({ "fromPolicy": { "name": name } }));
    let from_snapshot = |name: &str| {
        let source = serde_json::json!({ "snapshotRef": { "name": name } });
        held_restore(source)
    };
    assert_eq!(
        key(&from_policy("on-nas")).as_deref(),
        Some("Repository/media/nas")
    );
    assert_eq!(key(&from_policy("missing")), None);
    assert_eq!(
        key(&from_snapshot("nightly-1")).as_deref(),
        Some("Repository/media/pinned")
    );
    assert_eq!(key(&from_snapshot("missing")), None);
    let mut explicit = from_policy("on-nas");
    explicit.spec.repository =
        serde_json::from_value(serde_json::json!({ "name": "other", "namespace": "infra" })).ok();
    assert_eq!(
        key(&explicit).as_deref(),
        Some("Repository/infra/other"),
        "an explicit repository wins"
    );
}
