//! Whole requests through [`router`](super::router) against a stand-in API
//! server: what a handler asks for, tolerates and hands on, which a test of its
//! pure half cannot see.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{StatusCode, Uri};
use serde_json::{Value, json};

use super::extractor_rejection_tests::{get_from, wired_state_at};

mod kopia_server;

/// What the stand-in answers: one object, the items of a list, a refusal, or a
/// failure of its own.
#[derive(Clone)]
enum Reply {
    Object(Value),
    Items(Vec<Value>),
    Refused,
    Broken,
}

/// A stand-in API server. A path ending in one of `replies`' keys gets that
/// reply, the longest key winning; every other list is empty.
async fn apiserver(replies: Vec<(&str, Reply)>) -> String {
    logging_apiserver(replies, Arc::default()).await
}

/// The reads of one named repository an API server got, and how many of them were
/// open at once.
#[derive(Default)]
struct RepositoryReads {
    paths: Mutex<Vec<String>>,
    open: AtomicUsize,
    most_open: AtomicUsize,
}

/// [`apiserver`], writing down every `GET` of one named repository. It answers those
/// slowly enough for reads made together to overlap.
async fn logging_apiserver(replies: Vec<(&str, Reply)>, reads: Arc<RepositoryReads>) -> String {
    let replies: Arc<BTreeMap<String, Reply>> = Arc::new(
        replies
            .into_iter()
            .map(|(path, reply)| (path.to_string(), reply))
            .collect(),
    );
    let answer = move |uri: Uri| {
        let replies = Arc::clone(&replies);
        let reads = Arc::clone(&reads);
        async move {
            if uri.path().contains("repositories/") {
                reads.paths.lock().unwrap().push(uri.path().to_string());
                let open = reads.open.fetch_add(1, Ordering::SeqCst) + 1;
                reads.most_open.fetch_max(open, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(20)).await;
                reads.open.fetch_sub(1, Ordering::SeqCst);
            }
            let reply = replies
                .iter()
                .filter(|(path, _)| uri.path().ends_with(path.as_str()))
                .max_by_key(|(path, _)| path.len())
                .map_or(Reply::Items(Vec::new()), |(_, reply)| reply.clone());
            match reply {
                Reply::Object(object) => (StatusCode::OK, axum::Json(object)),
                Reply::Items(items) => (
                    StatusCode::OK,
                    axum::Json(json!({
                        "apiVersion": "v1", "kind": "List", "metadata": {}, "items": items,
                    })),
                ),
                Reply::Refused => (
                    StatusCode::FORBIDDEN,
                    axum::Json(json!({
                        "apiVersion": "v1", "kind": "Status", "status": "Failure",
                        "message": "User cannot list", "reason": "Forbidden", "code": 403,
                    })),
                ),
                Reply::Broken => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    axum::Json(json!({
                        "apiVersion": "v1", "kind": "Status", "status": "Failure",
                        "message": "etcd timeout", "reason": "InternalError", "code": 500,
                    })),
                ),
            }
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let app = axum::Router::new().fallback(answer);
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

async fn ok(url: &str, uri: &str) -> Value {
    let (status, _, body) = get_from(wired_state_at(url), uri).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body
}

fn object(kind: &str, namespace: &str, name: &str, spec: Value, status: Value) -> Value {
    json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": kind,
        "metadata": {
            "name": name, "namespace": namespace, "creationTimestamp": "2026-01-01T00:00:00Z",
        },
        "spec": spec, "status": status,
    })
}

fn policy(repositories: Value) -> Value {
    object(
        "SnapshotPolicy",
        "media",
        "nightly",
        json!({ "repositories": repositories, "sources": [{ "pvc": { "name": "data" } }] }),
        json!({}),
    )
}

/// One kind's entry in the overview.
fn kind<'a>(overview: &'a Value, kind: &str) -> &'a Value {
    let kinds = overview["kinds"].as_array().unwrap();
    kinds.iter().find(|k| k["kind"] == kind).unwrap()
}

/// One kind's tally from the overview, as `{state: count}`.
fn tally(overview: &Value, name: &str) -> BTreeMap<String, u64> {
    kind(overview, name)["byHealth"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            (
                h["health"].as_str().unwrap().to_string(),
                h["count"].as_u64().unwrap(),
            )
        })
        .collect()
}

fn node<'a>(graph: &'a Value, id: &str) -> &'a Value {
    graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == id)
        .unwrap_or_else(|| panic!("no {id} in {graph}"))
}

#[tokio::test]
async fn the_overview_leaves_out_a_restore_that_failed_long_ago() {
    let restore = |name: &str, phase: &str| {
        object(
            "Restore",
            "media",
            name,
            json!({
                "source": { "snapshotRef": { "name": "s" } },
                "target": { "pvcRef": { "name": "data" } },
            }),
            json!({ "phase": phase }),
        )
    };
    let url = apiserver(vec![(
        "/restores",
        Reply::Items(vec![restore("old", "Failed"), restore("live", "Restoring")]),
    )])
    .await;
    let overview = ok(&url, "/overview").await;
    assert_eq!(
        tally(&overview, "restore"),
        [("pending".to_string(), 1)].into()
    );
}

/// A caller who may list policies but no repositories still gets the graph.
#[tokio::test]
async fn the_graph_answers_a_caller_who_may_not_list_repositories() {
    let url = apiserver(vec![
        ("/repositories", Reply::Refused),
        ("/clusterrepositories", Reply::Refused),
        (
            "/snapshotpolicies",
            Reply::Items(vec![policy(json!([
                { "kind": "Repository", "name": "nas" },
                { "kind": "ClusterRepository", "name": "shared" },
            ]))]),
        ),
    ])
    .await;
    for uri in ["/graph", "/graph?namespace=media"] {
        let graph = ok(&url, uri).await;
        for id in ["Repository/media/nas", "ClusterRepository/shared"] {
            assert_eq!(node(&graph, id)["presence"], "notVisible", "{uri}");
        }
    }
}

/// An event note reaches the doctor page masked, in the sentence and in the
/// finding, exactly as `/events` masks it.
#[tokio::test]
async fn doctor_masks_the_event_text_it_quotes() {
    let url = apiserver(vec![(
        "/events",
        Reply::Items(vec![json!({
            "metadata": { "name": "e", "namespace": "media" },
            "eventTime": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
            "type": "Warning",
            "reason": "ConnectFailed",
            "note": "kopia said: --password hunter2",
            "regarding": {
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Repository", "namespace": "media", "name": "nas",
            },
        })]),
    )])
    .await;
    let report = ok(&url, "/doctor?checks=recent-warnings").await;
    let text = report.to_string();
    assert!(!text.contains("hunter2"), "{text}");
    let check = &report["checks"][0];
    assert!(check["what"].as_str().unwrap().contains("--password ***"));
    assert_eq!(
        check["objects"][0]["message"],
        "ConnectFailed: kopia said: --password ***"
    );
}

/// Where a policy's repository is in another namespace, every screen has to
/// give the same answer, however its own list was narrowed.
#[tokio::test]
async fn a_policys_health_is_the_same_on_every_screen() {
    let repository = object(
        "Repository",
        "infra",
        "nas",
        json!({
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "pw" } },
        }),
        json!({ "phase": "Ready" }),
    );
    let key = "Repository/infra/nas";
    // What `infra` answers, and then: health, what is missing, what is not
    // visible, and how the graph draws the repository.
    for (infra, health, missing, unseen, presence) in [
        (
            Reply::Items(vec![]),
            "failed",
            json!([key]),
            json!([]),
            "missing",
        ),
        (
            Reply::Refused,
            "unknown",
            json!([]),
            json!([key]),
            "notVisible",
        ),
        (
            Reply::Items(vec![repository]),
            "healthy",
            json!([]),
            json!([]),
            // It exists, outside what a `?namespace=media` graph draws.
            "notVisible",
        ),
    ] {
        let refs = json!([{ "kind": "Repository", "name": "nas", "namespace": "infra" }]);
        let policy = policy(refs);
        let url = apiserver(vec![
            // Cluster-wide, a caller restricted to `media` is refused.
            ("/v1alpha1/repositories", infra.clone()),
            ("/namespaces/infra/repositories", infra),
            ("/snapshotpolicies", Reply::Items(vec![policy.clone()])),
            ("/snapshotpolicies/nightly", Reply::Object(policy)),
        ])
        .await;
        for uri in ["/policies", "/policies?namespace=media"] {
            let row = ok(&url, uri).await[0].clone();
            assert_eq!(row["health"], health, "{uri}");
            assert_eq!(row["missingRepositories"], missing, "{uri}");
            assert_eq!(row["notVisibleRepositories"], unseen, "{uri}");
        }
        for uri in ["/overview", "/overview?namespace=media"] {
            let overview = ok(&url, uri).await;
            // What the caller may not see is counted apart from an unknown
            // phase, which is something to look into.
            let counted = tally(&overview, "snapshotPolicy");
            let policies = kind(&overview, "snapshotPolicy");
            assert_eq!(policies["total"], 1, "{uri}");
            if presence == "notVisible" && health == "unknown" {
                assert!(counted.is_empty(), "{uri}: {counted:?}");
                assert_eq!(policies["notVisible"], 1, "{uri}");
            } else {
                assert_eq!(counted, [(health.to_string(), 1)].into(), "{uri}");
                assert_eq!(policies["notVisible"], 0, "{uri}");
            }
        }
        let graph = ok(&url, "/graph?namespace=media").await;
        assert_eq!(node(&graph, "Policy/media/nightly")["health"], health);
        assert_eq!(node(&graph, key)["presence"], presence);

        let detail = ok(&url, "/policies/media/nightly").await;
        assert_eq!(detail["row"]["health"], health);
        assert_eq!(detail["row"]["missingRepositories"], missing);
        assert_eq!(detail["row"]["notVisibleRepositories"], unseen);
    }
}

/// A lookup in one referenced namespace is context: when it breaks, that
/// repository is not visible and the page still answers. The page's own list is
/// not context, and its failure is still an error.
#[tokio::test]
async fn one_broken_namespace_does_not_fail_the_page_but_its_own_list_does() {
    let policies = Reply::Items(vec![policy(json!([
        { "kind": "Repository", "name": "nas", "namespace": "infra" },
    ]))]);
    let url = apiserver(vec![
        ("/snapshotpolicies", policies.clone()),
        ("/namespaces/infra/repositories", Reply::Broken),
    ])
    .await;
    let row = ok(&url, "/policies?namespace=media").await[0].clone();
    assert_eq!(row["health"], "unknown");
    assert_eq!(
        row["notVisibleRepositories"],
        json!(["Repository/infra/nas"])
    );
    ok(&url, "/overview?namespace=media").await;
    ok(&url, "/graph?namespace=media").await;

    let url = apiserver(vec![
        ("/snapshotpolicies", policies),
        ("/namespaces/media/repositories", Reply::Broken),
    ])
    .await;
    for page in ["/policies", "/overview", "/graph"] {
        let uri = format!("{page}?namespace=media");
        let (status, _, body) = get_from(wired_state_at(&url), &uri).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{uri}: {body}");
    }
}
