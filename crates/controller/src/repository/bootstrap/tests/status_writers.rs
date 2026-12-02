//! The generic status writers shared by both kinds (CTL-C-3): the seed-park
//! writer's guarded write, and the bootstrap result read-back.

use std::sync::{Arc, Mutex};

use http::StatusCode;
use k8s_openapi::api::core::v1::ConfigMap;
use kube::ResourceExt;
use serde_json::{Value, json};

use crate::repository::shared::RepoObject;
use crate::repository::status::{park_on_seed_source, parse_bootstrap_result};
use crate::repository::tests::fixtures::{self, Log};

/// Park `repo` on a seed source against an apiserver whose GET returns
/// `fresh`; returns the PATCH bodies issued.
async fn park<R: RepoObject>(repo: &R, fresh: Value) -> Vec<Value> {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let client =
        fixtures::recording_client(log.clone(), move |_, _| (StatusCode::OK, fresh.clone()));
    let api = repo.api(&client);
    park_on_seed_source(
        repo,
        &api,
        &repo.name_any(),
        &kopiur_api::gates::SEED_SOURCE_NOT_READY_GATE,
        "the seed source is not ready",
    )
    .await
    .expect("park");
    log.lock()
        .expect("log")
        .iter()
        .filter(|s| s.line.starts_with("PATCH"))
        .map(|s| s.body.clone())
        .collect()
}

/// The park writer re-reads the object FRESH and writes only on a change: the
/// first park writes `Pending` + the gate; parking again on top of that exact
/// status writes nothing — for both kinds.
#[tokio::test]
async fn park_on_seed_source_is_a_guarded_write_for_both_kinds() {
    async fn check<R: RepoObject>(repo: R) {
        let mut fresh = serde_json::to_value(&repo).expect("object json");
        let patches = park(&repo, fresh.clone()).await;
        assert_eq!(patches.len(), 1, "{}: first park writes", R::KIND_STR);
        assert_eq!(
            patches[0]["status"]["phase"],
            json!("Pending"),
            "{}",
            R::KIND_STR
        );
        let seeded = patches[0]["status"]["conditions"]
            .as_array()
            .expect("conditions")
            .iter()
            .any(|c| c["type"] == json!(kopiur_api::consts::SEEDED_CONDITION));
        assert!(seeded, "{}: the gate row is written", R::KIND_STR);

        // Second pass: the fresh read now carries exactly that status.
        fresh["status"] = patches[0]["status"].clone();
        let patches = park(&repo, fresh).await;
        assert!(
            patches.is_empty(),
            "{}: an unchanged park is byte-silent: {patches:?}",
            R::KIND_STR
        );
    }
    check(fixtures::namespaced(json!({}), json!({}))).await;
    check(fixtures::cluster(json!({}), json!({}))).await;
}

/// One read-back for both kinds (it used to exist twice).
#[test]
fn read_bootstrap_result_parses_cm() {
    let cm = |data: Option<&str>| ConfigMap {
        data: data.map(|d| {
            std::collections::BTreeMap::from([(
                kopiur_mover::bootstrap::RESULT_CONFIGMAP_KEY.to_string(),
                d.to_string(),
            )])
        }),
        ..Default::default()
    };
    let parsed = parse_bootstrap_result(
        &cm(Some(r#"{"success":true,"uniqueId":"U1"}"#)),
        "nas-discovery",
    )
    .expect("parses")
    .expect("present");
    assert!(parsed.success);
    assert_eq!(parsed.unique_id.as_deref(), Some("U1"));
    // No result key yet: not an error, just not written.
    assert!(
        parse_bootstrap_result(&cm(None), "nas-discovery")
            .expect("absent is ok")
            .is_none()
    );
    // Garbage: an Invariant naming the ConfigMap.
    let err = parse_bootstrap_result(&cm(Some("{not json")), "nas-discovery").expect_err("garbage");
    assert!(err.to_string().contains("nas-discovery"), "{err}");
}
