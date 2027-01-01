//! The mass-deletion breaker and Snapshots that are kept because of a kopia server. Their
//! deletes pile up while nothing is deleted, so what counts is what happens once the
//! server lets them through.

use serde_json::{Value, json};

use super::deletion_world::{Pass, World};
use super::server_deletes::{
    CONDITION, finished, locked_out, minutes_ago, ours, server_spec, world,
};

/// `KopiaSnapshotDeleted=False` for `reason`, written so long ago that a retry is due.
fn kept_for_a_while(name: &str, reason: &str) -> Value {
    let mut kept = ours(name);
    kept["status"]["conditions"] = json!([{ "type": CONDITION, "status": "False",
        "reason": reason, "message": "", "lastTransitionTime": minutes_ago(31) }]);
    kept
}

fn crowd(count: usize, reason: &str) -> Vec<Value> {
    (0..count)
        .map(|i| kept_for_a_while(&format!("kept-{i}"), reason))
        .collect()
}

fn held(pass: &Pass) -> bool {
    assert!(pass.result.is_ok(), "{:?}", pass.result);
    pass.writes.iter().any(|(_, body)| {
        let conditions = body["status"]["conditions"].as_array();
        conditions.is_some_and(|all| {
            all.iter()
                .any(|c| c["type"] == "DeletionHeld" && c["status"] == "True")
        })
    })
}

/// Reconcile `name` and keep what it wrote on its own status, like the cluster would.
async fn settle(world: &mut World, name: &str) -> Pass {
    let pass = world.reconcile(name).await;
    let line = format!("/snapshots/{name}/status");
    let object = world
        .snapshots
        .iter_mut()
        .find(|s| s["metadata"]["name"] == name)
        .unwrap();
    for (l, body) in &pass.writes {
        if let (true, Some(fields)) = (l.ends_with(&line), body["status"].as_object()) {
            let status = object["status"].as_object_mut().unwrap();
            status.extend(fields.clone());
        }
    }
    pass
}

/// The deletes come in one by one, so none of them ever sees a crowd that was let
/// through before it. When the login works again, or the repository may be written to
/// again, all of them would go together.
#[tokio::test]
async fn a_trickle_while_nothing_can_be_deleted_trips_the_breaker_afterwards() {
    let mut read_only = locked_out("Ready", "Suspended");
    read_only["spec"] = server_spec(json!({ "mode": "ReadOnly" }));
    for blocked in [locked_out("Failed", "ServerAccessDenied"), read_only] {
        let mut cluster = world(vec![]);
        let works = cluster.repository.clone();
        cluster.repository = blocked;
        for i in 0..12 {
            let name = format!("s{i}");
            cluster.snapshots.push(ours(&name));
            let pass = settle(&mut cluster, &name).await;
            assert!(pass.work_spec().is_none(), "{:?}", pass.lines());
        }
        cluster.repository = works;
        for i in 0..12 {
            let name = format!("s{i}");
            let pass = settle(&mut cluster, &name).await;
            assert!(pass.work_spec().is_none(), "{name}: {:?}", pass.lines());
            // The last ones were held already, so nothing is written for them.
            let conditions = cluster.snapshots[i]["status"]["conditions"].clone();
            assert!(conditions.to_string().contains("DeletionHeld"), "{name}");
            assert!(held(&pass) || pass.lines().is_empty(), "{name}");
        }
    }
}

/// The server's access rules protect a dozen snapshots, or hide them. That is no reason
/// to hold up a delete that has nothing to do with them, and it does not take them along.
#[tokio::test]
async fn kept_snapshots_do_not_hold_up_an_unrelated_delete() {
    for reason in [
        "KopiaServerRefusedDelete",
        "KopiaSnapshotNotVisible",
        "SnapshotRepositoryUnknown",
    ] {
        let mut all = crowd(12, reason);
        all.push(ours("a"));
        let pass = world(all).reconcile("a").await;
        let spec = pass.work_spec().expect(reason).to_string();
        assert!(spec.contains("k-a") && !spec.contains("k-kept"), "{spec}");
    }
}

/// They were tried one by one, each while the others did not count. Together they never
/// passed the breaker, so they do not go together either once the server allows it.
#[tokio::test]
async fn a_crowd_that_was_refused_passes_the_breaker_before_it_is_tried_again() {
    for reason in ["KopiaServerRefusedDelete", "KopiaSnapshotNotVisible"] {
        let mut cluster = world(crowd(12, reason));
        let pass = cluster.reconcile("kept-0").await;
        assert!(pass.work_spec().is_none(), "{reason}: {:?}", pass.lines());
        assert!(held(&pass), "{reason}: {:?}", pass.lines());

        // The usual acknowledgement lets them go.
        let key = kopiur_api::consts::ALLOW_MASS_DELETION_ANNOTATION;
        cluster.repository["metadata"]["annotations"] = json!({ key: minutes_ago(1) });
        let pass = cluster.reconcile("kept-0").await;
        assert!(pass.work_spec().is_some(), "{reason}: {:?}", pass.lines());

        // And a few need none.
        let pass = world(crowd(5, reason)).reconcile("kept-0").await;
        assert!(pass.work_spec().is_some(), "{reason}: {:?}", pass.lines());
    }
}

/// The first dozen, deleted one after the other under a missing access rule.
#[tokio::test]
async fn a_trickle_of_refused_deletes_is_held_once_access_is_granted() {
    let mut cluster = world(vec![]);
    for i in 0..12 {
        let name = format!("s{i}");
        cluster.snapshots.push(ours(&name));
        let mut tried = finished(cluster.clone(), "Failed", 0, &[(&name, json!("refused"))]);
        settle(&mut tried, &name).await;
        cluster.snapshots = tried.snapshots;
    }
    for snapshot in &mut cluster.snapshots {
        let conditions = snapshot["status"]["conditions"].as_array_mut().unwrap();
        let kept = conditions.iter_mut().find(|c| c["type"] == CONDITION);
        kept.expect("refused")["lastTransitionTime"] = json!(minutes_ago(31));
    }
    for i in 0..12 {
        let pass = cluster.reconcile(&format!("s{i}")).await;
        assert!(pass.work_spec().is_none(), "s{i}: {:?}", pass.lines());
        assert!(held(&pass), "s{i}");
    }
}
