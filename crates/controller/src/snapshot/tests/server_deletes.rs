//! Deleting Snapshots behind a kopia server, through the whole reconcile.

use serde_json::{Value, json};

use super::deletion_world::{Pass, World, deleted, job, repository};
use crate::consts::{REPOSITORY_UID_LABEL, SKIP_SNAPSHOT_CLEANUP_ANNOTATION};

const CONDITION: &str = "KopiaSnapshotDeleted";

fn minutes_ago(minutes: i64) -> String {
    let time = chrono::Utc::now() - chrono::Duration::minutes(minutes);
    time.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn server_spec(extra: Value) -> Value {
    let mut spec = json!({ "backend": { "kopiaServer": {
        "url": "https://kopia:51515",
        "login": { "username": "kopiur", "hostname": "cluster-a",
                   "passwordSecretRef": { "name": "login" } } } } });
    spec.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    spec
}

/// A deleted Snapshot that is known to have been taken in the repository.
fn ours(name: &str) -> Value {
    let mut snapshot = deleted(name, &format!("/pvc/{name}"));
    snapshot["metadata"]["labels"][REPOSITORY_UID_LABEL] = json!("uid-nas");
    snapshot
}

fn world(snapshots: Vec<Value>) -> World {
    World {
        repository: repository(server_spec(json!({})), "kopia-server:https://kopia:51515"),
        snapshots,
        ..World::default()
    }
}

/// `world` with a Job for all its snapshots that finished `minutes` ago, and its report.
fn finished(mut world: World, state: &str, minutes: i64, outcomes: &[(&str, Value)]) -> World {
    let names: Vec<&str> = outcomes.iter().map(|(name, _)| *name).collect();
    world.jobs = vec![job("j", &names, state, &minutes_ago(minutes))];
    let members: Vec<Value> = outcomes
        .iter()
        .map(|(name, outcome)| {
            json!({ "uid": format!("uid-{name}"), "snapshotId": format!("k-{name}"),
                    "outcome": outcome })
        })
        .collect();
    let report = json!({ "members": members }).to_string();
    world.configmaps = vec![json!({ "metadata": { "name": "j", "namespace": "billing",
        "creationTimestamp": minutes_ago(minutes + 1) }, "data": { "result.json": report } })];
    world
}

/// The last `KopiaSnapshotDeleted` written on `name`, as `(status, reason, message)`.
fn verdict(pass: &Pass, name: &str) -> Option<(String, String, String)> {
    let line = format!("/snapshots/{name}/status");
    pass.writes.iter().rev().find_map(|(l, body)| {
        let conditions = body["status"]["conditions"].as_array()?;
        let c = conditions.iter().find(|c| c["type"] == CONDITION)?;
        let field = |f: &str| c[f].as_str().unwrap_or_default().to_string();
        l.ends_with(&line)
            .then(|| (field("status"), field("reason"), field("message")))
    })
}

fn deletes(pass: &Pass, what: &str) -> bool {
    pass.lines()
        .iter()
        .any(|l| l.starts_with("DELETE") && l.ends_with(what))
}

/// The run gets a report of its own, there before the Job is, and the login's password.
#[tokio::test]
async fn a_wave_reports_per_member() {
    let pass = world(vec![ours("a"), ours("b")]).reconcile("a").await;
    pass.result.as_ref().expect("the wave starts");
    let lines = pass.lines();
    let position = |needle: &str| lines.iter().position(|l| l.contains(needle));
    let (report, created) = (position("/configmaps"), position("/jobs"));
    assert!(report.is_some() && report < created, "{lines:?}");
    let job = pass
        .write("POST /apis/batch/v1/namespaces/billing/jobs")
        .unwrap();
    let cm = pass
        .write("POST /api/v1/namespaces/billing/configmaps")
        .unwrap();
    assert_eq!(job["metadata"]["name"], cm["metadata"]["name"]);
    assert_eq!(
        job["metadata"]["labels"]["kopiur.home-operations.com/delete-repo"],
        cm["metadata"]["labels"]["kopiur.home-operations.com/delete-repo"]
    );
    let env = job["spec"]["template"]["spec"]["containers"][0]["env"].to_string();
    assert!(env.contains(cm["metadata"]["name"].as_str().unwrap()));
    let spec = pass.work_spec().expect("a work spec");
    let items = &spec["operation"]["snapshotDeleteBatch"]["items"];
    assert_eq!(items.as_array().map(Vec::len), Some(2), "{spec}");
    assert_eq!(items[0]["anchor"]["username"], "pg", "{spec}");
}

/// The Job failed, but this member is gone. Waiting for the others would lose that.
#[tokio::test]
async fn a_failed_job_releases_what_it_deleted_at_once() {
    let outcomes = [
        ("a", json!("deleted")),
        ("b", json!("gone")),
        ("c", json!("refused")),
        (
            "d",
            json!({ "failed": { "class": "RepositoryUnavailable" } }),
        ),
        ("e", json!("notAttempted")),
        ("f", json!("hidden")),
    ];
    let snapshots = outcomes.iter().map(|(name, _)| ours(name)).collect();
    let world = finished(world(snapshots), "Failed", 0, &outcomes);
    for (name, released) in [
        ("a", true),
        ("b", true),
        ("c", false),
        ("d", false),
        ("e", false),
        ("f", false),
    ] {
        let pass = world.reconcile(name).await;
        assert_eq!(pass.released(name), released, "{name}: {:?}", pass.lines());
        assert!(!deletes(&pass, "/jobs/j"), "{name}: others still read it");
        pass.result.expect("the pass succeeds");
    }
}

/// What the user gets to read about a snapshot that stays.
#[tokio::test]
async fn a_kept_snapshot_says_why_and_what_to_do() {
    let commands = [
        "kopia server acl add --user kopiur@cluster-a --access FULL --target type=snapshot",
        "kopia server acl add --user kopiur@cluster-a --access FULL --target type=policy",
    ];
    for (outcome, reason, more) in [
        (
            "refused",
            "KopiaServerRefusedDelete",
            vec!["it still exists"],
        ),
        (
            "hidden",
            "KopiaSnapshotNotVisible",
            vec![
                "cannot tell which",
                "probably gone",
                "`kopia snapshot list --all --json`",
                "does still exist",
            ],
        ),
    ] {
        let world = finished(
            world(vec![ours("a")]),
            "Failed",
            0,
            &[("a", json!(outcome))],
        );
        let pass = world.reconcile("a").await;
        let (status, why, message) = verdict(&pass, "a").expect(outcome);
        assert_eq!((status.as_str(), why.as_str()), ("False", reason));
        for part in commands.iter().chain(&more).chain(&[
            "kopiur@cluster-a",
            "k-a",
            "pg@billing:/pvc/a",
            SKIP_SNAPSHOT_CLEANUP_ANNOTATION,
        ]) {
            assert!(message.contains(part), "{outcome}: {part}: {message}");
        }
        // Not the usual minute.
        let wait = format!("{:?}", pass.result.unwrap());
        assert!(wait.contains("1800s"), "{outcome}: {wait}");
    }
}

/// `b` deleted its snapshot but has not reconciled since. Its verdict is written on it
/// before the Job and the report go, so that nobody has to ask the server again.
#[tokio::test]
async fn verdicts_outlive_the_job_that_reached_them() {
    let outcomes = [
        ("a", json!("notAttempted")),
        ("b", json!("deleted")),
        ("c", json!("hidden")),
    ];
    let snapshots = vec![ours("a"), ours("b"), ours("c")];
    let old = finished(world(snapshots), "Failed", 5, &outcomes);
    let pass = old.reconcile("a").await;
    let lines = pass.lines();
    let position = |needle: &str| lines.iter().position(|l| l.contains(needle));
    assert_eq!(verdict(&pass, "b").expect("recorded").0, "True");
    assert_eq!(
        verdict(&pass, "c").expect("recorded").1,
        "KopiaSnapshotNotVisible"
    );
    let gone = position("DELETE /api/v1/namespaces/billing/configmaps/j");
    assert!(position("/snapshots/b/status") < gone, "{lines:?}");
    assert!(position("/snapshots/c/status") < gone, "{lines:?}");
    assert!(gone < position("DELETE /apis/batch/v1/namespaces/billing/jobs/j"));

    // And `b` lets go on its own, with no Job and not even a repository.
    let mut b = ours("b");
    b["status"]["conditions"] = json!([{ "type": CONDITION, "status": "True",
        "reason": "KopiaSnapshotGone", "message": "", "lastTransitionTime": minutes_ago(5) }]);
    let mut alone = world(vec![b]);
    alone.repository["metadata"]["name"] = json!("another");
    let pass = alone.reconcile("b").await;
    assert!(pass.released("b"), "{:?}", pass.lines());
}

/// If a verdict cannot be written down, the Job and its report stay.
#[tokio::test]
async fn a_job_whose_verdicts_cannot_be_recorded_stays() {
    let outcomes = [("a", json!("notAttempted")), ("b", json!("deleted"))];
    let mut old = finished(world(vec![ours("a"), ours("b")]), "Failed", 5, &outcomes);
    old.broken = Some("/snapshots/b");
    let pass = old.reconcile("a").await;
    assert!(!deletes(&pass, "/jobs/j"), "{:?}", pass.lines());
    assert!(!deletes(&pass, "/configmaps/j"), "{:?}", pass.lines());
}

/// Somebody deleted the Job by hand. Its report still counts.
#[tokio::test]
async fn a_report_without_its_job_still_counts() {
    let outcomes = [("a", json!("deleted"))];
    let mut left = finished(world(vec![ours("a")]), "Failed", 5, &outcomes);
    left.jobs.clear();
    let pass = left.reconcile("a").await;
    assert!(pass.released("a"), "{:?}", pass.lines());
    assert!(deletes(&pass, "/configmaps/j"), "{:?}", pass.lines());

    // A young one belongs to a Job that is just being created.
    let mut starting = finished(world(vec![ours("a")]), "Failed", 0, &outcomes);
    starting.jobs.clear();
    let pass = starting.reconcile("a").await;
    assert!(!deletes(&pass, "/configmaps/j"), "{:?}", pass.lines());
}

/// Half an hour after the refusal it is tried again, and not before. A member that is
/// resting is not taken along by a neighbour's wave either.
#[tokio::test]
async fn a_refused_snapshot_rests_before_the_next_try() {
    let refused = |minutes: i64| {
        let mut a = ours("a");
        a["status"]["conditions"] = json!([{ "type": CONDITION, "status": "False",
            "reason": "KopiaServerRefusedDelete", "message": "",
            "lastTransitionTime": minutes_ago(minutes) }]);
        a
    };
    let pass = world(vec![refused(10)]).reconcile("a").await;
    assert!(pass.work_spec().is_none(), "{:?}", pass.lines());
    let pass = world(vec![refused(31)]).reconcile("a").await;
    assert!(pass.work_spec().is_some(), "{:?}", pass.lines());

    let pass = world(vec![refused(10), ours("b")]).reconcile("b").await;
    let spec = pass.work_spec().expect("a wave for b").to_string();
    assert!(spec.contains("k-b") && !spec.contains("k-a"), "{spec}");
}

/// `nas` was an S3 repository once and is a kopia server now. The server has no snapshot
/// of that ID, and the bucket still does.
#[tokio::test]
async fn a_snapshot_of_an_earlier_repository_is_never_asked_about() {
    let mut older = ours("b");
    older["metadata"]["labels"][REPOSITORY_UID_LABEL] = json!("uid-of-the-old-nas");
    for snapshot in [deleted("b", "/pvc/b"), older] {
        let pass = world(vec![snapshot.clone()]).reconcile("b").await;
        assert!(pass.work_spec().is_none(), "{:?}", pass.lines());
        assert!(!pass.released("b"));
        let (status, reason, message) = verdict(&pass, "b").expect("a condition");
        assert_eq!(
            (status.as_str(), reason.as_str()),
            ("False", "SnapshotRepositoryUnknown")
        );
        for part in [
            "Repository billing/nas",
            SKIP_SNAPSHOT_CLEANUP_ANNOTATION,
            "where the old one kept it",
        ] {
            assert!(message.contains(part), "{part}: {message}");
        }
        // Nor does a neighbour's wave take it along.
        let pass = world(vec![ours("a"), snapshot]).reconcile("a").await;
        let spec = pass.work_spec().expect("a wave for a").to_string();
        assert!(spec.contains("k-a") && !spec.contains("k-b"), "{spec}");
    }
}

/// The server would carry the delete out, so it is never started.
#[tokio::test]
async fn a_read_only_server_repository_is_not_deleted_from() {
    let mut world = world(vec![ours("a")]);
    world.repository["spec"] = server_spec(json!({ "mode": "ReadOnly" }));
    let pass = world.reconcile("a").await;
    assert!(pass.work_spec().is_none(), "{:?}", pass.lines());
    assert!(!pass.released("a"));
    let (_, reason, message) = verdict(&pass, "a").expect("a condition");
    assert_eq!(reason, "RepositoryReadOnly");
    assert!(message.contains("spec.mode: ReadWrite"), "{message}");
}

/// The escape hatch every one of these messages names does work.
#[tokio::test]
async fn the_skip_annotation_gives_a_snapshot_up() {
    let mut given_up = ours("a");
    given_up["metadata"]["annotations"] = json!({ SKIP_SNAPSHOT_CLEANUP_ANNOTATION: "true" });
    let pass = world(vec![given_up]).reconcile("a").await;
    assert!(pass.released("a"), "{:?}", pass.lines());
    assert!(pass.work_spec().is_none());
}

/// The repository `nas`, which the server does not let in for the reason `class`.
fn locked_out(phase: &str, class: &str) -> Value {
    let mut nas = repository(server_spec(json!({})), "kopia-server:https://kopia:51515");
    nas["status"]["phase"] = json!(phase);
    nas["status"]["conditions"] = json!([{ "type": "Ready", "status": "False", "reason": class,
        "message": "", "lastTransitionTime": minutes_ago(5) }]);
    nas
}

/// Without a login every delete run fails the same way. None is started until the
/// repository connects again, and the Snapshot says what is wrong and not only that a
/// run ended.
#[tokio::test]
async fn a_refused_login_starts_no_deletes_and_is_named() {
    for (class, cause) in [
        ("ServerAccessDenied", "refuses the login kopiur@cluster-a"),
        ("ServerCertificateUntrusted", "certificate"),
    ] {
        for phase in ["Failed", "Degraded", "Initializing"] {
            let mut waiting = world(vec![ours("a"), ours("b")]);
            waiting.repository = locked_out(phase, class);
            // The run that failed before the repository noticed: it has no report.
            let mut after_a_run = waiting.clone();
            after_a_run.jobs = vec![job("j", &["a", "b"], "Failed", &minutes_ago(0))];
            for world in [waiting, after_a_run] {
                let pass = world.reconcile("a").await;
                assert!(pass.work_spec().is_none(), "{class}: {:?}", pass.lines());
                assert!(!pass.released("a"));
                let (status, reason, message) = verdict(&pass, "a").expect("a condition");
                assert_eq!(
                    (status.as_str(), reason.as_str()),
                    ("False", "RepositoryRefusedByServer")
                );
                for part in [
                    cause,
                    "Repository billing/nas",
                    "Fix: ",
                    "k-a",
                    SKIP_SNAPSHOT_CLEANUP_ANNOTATION,
                ] {
                    assert!(message.contains(part), "{part}: {message}");
                }
                let wait = format!("{:?}", pass.result.unwrap());
                assert!(wait.contains("300s"), "{wait}");
            }
        }
    }
    // An outage is worth trying again, and so is a repository that is back.
    let mut a = ours("a");
    a["status"]["conditions"] = json!([{ "type": CONDITION, "status": "False",
        "reason": "RepositoryRefusedByServer", "message": "",
        "lastTransitionTime": minutes_ago(1) }]);
    let mut back = world(vec![a]);
    assert!(back.reconcile("a").await.work_spec().is_some());
    back.repository = locked_out("Degraded", "BackendUnreachable");
    assert!(back.reconcile("a").await.work_spec().is_some());
}

/// A run that ends without a report could not even connect. The repository is asked to
/// check, or it would say `Ready` until its next probe while the runs keep failing.
#[tokio::test]
async fn a_run_without_a_report_makes_the_repository_check() {
    let mut failed = world(vec![ours("a")]);
    failed.jobs = vec![job("j", &["a"], "Failed", &minutes_ago(0))];
    let pass = failed.reconcile("a").await;
    let asked = pass.write(
        "PATCH /apis/kopiur.home-operations.com/v1alpha1/namespaces/billing/repositories/nas",
    );
    let key = crate::consts::REVERIFY_REQUESTED_ANNOTATION;
    let asked = asked.unwrap_or_else(|| panic!("{:?}", pass.lines()));
    assert!(asked["metadata"]["annotations"][key].is_string(), "{asked}");
}

/// One mistake in the server's access rules keeps a dozen snapshots. They were let
/// through once and only wait for the server, so they do not hold up the next one.
#[tokio::test]
async fn kept_snapshots_do_not_trip_the_mass_deletion_breaker() {
    let crowd = |conditions: Value| {
        let mut all: Vec<Value> = (0..12)
            .map(|i| {
                let mut kept = ours(&format!("kept-{i}"));
                kept["status"]["conditions"] = conditions.clone();
                kept
            })
            .collect();
        all.push(ours("a"));
        world(all)
    };
    let kept = json!([{ "type": CONDITION, "status": "False",
        "reason": "KopiaServerRefusedDelete", "message": "",
        "lastTransitionTime": minutes_ago(5) }]);
    let pass = crowd(kept).reconcile("a").await;
    let spec = pass.work_spec().expect("a wave for a").to_string();
    assert!(spec.contains("k-a") && !spec.contains("k-kept"), "{spec}");
    // The breaker itself still works.
    let pass = crowd(json!([])).reconcile("a").await;
    assert!(pass.work_spec().is_none(), "{:?}", pass.lines());
}

/// A repository nobody can use as it is stored releases nothing: not one Snapshot, and
/// not a whole terminating namespace. And it says so, with the way out.
#[tokio::test]
async fn an_unusable_repository_releases_no_finalizer() {
    let unreadable = json!({ "backend": { "s3": { "bucket": "b" } } });
    let moved = server_spec(json!({}));
    let mut and_no_ca = moved.clone();
    and_no_ca["backend"]["kopiaServer"]["trust"] = json!({ "caBundle": { "name": "gone" } });
    for (what, spec, pin) in [
        (
            "another URL, and no CA bundle",
            and_no_ca,
            "kopia-server:https://old:51515",
        ),
        ("no password", unreadable, "9f3a"),
        ("another URL", moved, "kopia-server:https://old:51515"),
    ] {
        for terminating in [false, true] {
            let mut world = world(vec![ours("a")]);
            world.repository = repository(spec.clone(), pin);
            world.terminating = terminating;
            let pass = world.reconcile("a").await;
            assert!(!pass.released("a"), "{what} {terminating}");
            let err = pass.result.as_ref().expect_err(what).to_string();
            assert!(err.contains(SKIP_SNAPSHOT_CLEANUP_ANNOTATION), "{err}");
            let ready = pass.writes.iter().rev().find_map(|(line, body)| {
                let all = body["status"]["conditions"].as_array()?;
                let c = all.iter().find(|c| c["type"] == "Ready")?;
                line.ends_with("/snapshots/a/status").then(|| c.clone())
            });
            let ready = ready.unwrap_or_else(|| panic!("{what}: {:?}", pass.lines()));
            assert_eq!(ready["reason"], "RepositoryAccessInvalid", "{what}");
            let message = ready["message"].as_str().unwrap();
            assert!(
                message.contains(SKIP_SNAPSHOT_CLEANUP_ANNOTATION),
                "{message}"
            );
        }
    }
}

/// A policy that deletes nothing anyway does not wait for the repository either.
#[tokio::test]
async fn a_retained_snapshot_does_not_wait_for_an_unusable_repository() {
    let mut retained = ours("a");
    retained["spec"]["deletionPolicy"] = json!("Retain");
    let mut world = world(vec![retained]);
    world.repository = repository(json!({ "backend": { "s3": { "bucket": "b" } } }), "9f3a");
    world.terminating = true;
    let pass = world.reconcile("a").await;
    assert!(pass.released("a"), "{:?}", pass.lines());
}
