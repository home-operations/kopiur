//! `doctor -n media` with held work whose policy or Snapshot is in `infra`,
//! which the run does not list.

use super::*;

const OLD: i64 = 90 * 24 * 60;
const HOUR: std::time::Duration = std::time::Duration::from_secs(3600);
const BASE: &str = "/apis/kopiur.home-operations.com/v1alpha1/namespaces/infra";

fn held() -> Vec<serde_json::Value> {
    let reason = kopiur_api::consts::REPOSITORY_SUSPENDED_REASON;
    vec![condition("Ready", "False", reason, "held")]
}

fn held_snapshot(policy: &str) -> Snapshot {
    let mut s = snap_at("Pending", OLD, held());
    s.spec.policy_ref = Some(kopiur_api::common::PolicyRef {
        name: policy.into(),
        namespace: Some("infra".into()),
    });
    s
}

fn held_restore(source: serde_json::Value) -> Restore {
    let mut r = restore_at("Pending", OLD, held());
    r.spec.source = serde_json::from_value(source).expect("source fixture");
    r
}

fn from_policy(name: &str) -> Restore {
    held_restore(serde_json::json!({ "fromPolicy": { "name": name, "namespace": "infra" } }))
}

fn from_snapshot(name: &str) -> Restore {
    held_restore(serde_json::json!({ "snapshotRef": { "name": name, "namespace": "infra" } }))
}

fn object(kind: &str, name: &str, spec: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": kind,
        "metadata": { "name": name, "namespace": "infra" },
        "spec": spec,
    })
}

/// `infra` holds a policy and a Snapshot, both on its suspended `nas`. The
/// refs have no namespace, so they only resolve against `infra`.
fn infra(path: &str) -> (http::StatusCode, serde_json::Value) {
    let nas = serde_json::json!({ "name": "nas" });
    let body = match path.strip_prefix(BASE) {
        Some("/snapshotpolicies/shared") => object(
            "SnapshotPolicy",
            "shared",
            serde_json::json!({ "repository": nas, "sources": [{ "pvc": { "name": "data" } }] }),
        ),
        Some("/snapshots/nightly") => object(
            "Snapshot",
            "nightly",
            serde_json::json!({ "repository": nas }),
        ),
        Some("/repositories/nas") => object(
            "Repository",
            "nas",
            serde_json::json!({
                "backend": { "filesystem": { "path": "/repo" } },
                "encryption": {
                    "passwordSecretRef": { "name": "creds", "key": "KOPIA_PASSWORD" }
                },
                "suspend": true,
            }),
        ),
        _ => return crate::testutil::forbidden_status("refused"),
    };
    (http::StatusCode::OK, body)
}

/// Run the lookup over `w` in `scope`: the requests made, and what is reported.
async fn run(w: &mut Work, scope: Scope) -> (Vec<String>, Vec<ObjectFinding>) {
    let log = crate::testutil::RequestLog::default();
    let ctx = OpsCtx {
        client: crate::testutil::mock_client(log.clone(), |_, path| infra(path)),
        namespace: "media".to_string(),
        scope,
        field_manager: "kopiur-test".to_string(),
    };
    read_holders(&ctx, w, &[], HOUR, now()).await;
    let requests = log.lock().unwrap().clone();
    (requests, stuck(w, HOUR, now()).1)
}

fn media() -> Scope {
    Scope::Namespace("media".into())
}

#[tokio::test]
async fn work_held_through_a_source_in_another_namespace_is_not_stuck() {
    let mut w = work(
        vec![held_snapshot("shared"), held_snapshot("shared")],
        vec![from_policy("shared"), from_snapshot("nightly")],
    );
    let (requests, reported) = run(&mut w, media()).await;
    assert_eq!(
        requests,
        [
            format!("GET {BASE}/snapshotpolicies/shared"),
            format!("GET {BASE}/snapshots/nightly"),
            format!("GET {BASE}/repositories/nas"),
        ],
        "each reference is read once"
    );
    assert!(reported.is_empty(), "{reported:?}");
    assert_eq!(
        (w.snapshots.len(), w.policies.len()),
        (2, 0),
        "what was read outside the scope is not work to report on"
    );
}

#[tokio::test]
async fn a_refused_source_exempts_nothing_and_does_not_stop_the_others() {
    let mut w = work(
        vec![held_snapshot("a-refused"), held_snapshot("shared")],
        vec![from_snapshot("a-refused"), from_snapshot("nightly")],
    );
    let (_, reported) = run(&mut w, media()).await;
    assert_eq!(reported.len(), 2, "{reported:?}");
}

/// Nothing is read for work the repository could not excuse, for a Restore
/// that names its repository, or when every namespace was listed already.
#[tokio::test]
async fn a_source_nothing_depends_on_is_not_read() {
    let mut young = held_snapshot("shared");
    young.metadata.creation_timestamp = snap_at("Pending", 5, vec![]).metadata.creation_timestamp;
    let mut unheld = held_snapshot("shared");
    unheld.status.as_mut().expect("status").conditions.clear();
    let mut explicit = from_policy("shared");
    explicit.spec.repository =
        serde_json::from_value(serde_json::json!({ "name": "nas", "namespace": "infra" })).ok();
    let mut w = work(vec![young, unheld], vec![explicit]);
    let (requests, reported) = run(&mut w, media()).await;
    assert_eq!(requests, [format!("GET {BASE}/repositories/nas")]);
    assert_eq!(reported.len(), 1, "only the unheld one: {reported:?}");

    let mut everywhere = work(vec![held_snapshot("shared")], vec![]);
    let (requests, reported) = run(&mut everywhere, Scope::All).await;
    assert!(requests.is_empty(), "{requests:?}");
    assert_eq!(reported.len(), 1);
}

#[tokio::test]
async fn the_reads_outside_the_scope_are_bounded() {
    let restores = (0..80).map(|i| from_snapshot(&format!("s{i}"))).collect();
    let (requests, reported) = run(&mut work(vec![], restores), media()).await;
    assert_eq!(requests.len(), 50);
    assert_eq!(reported.len(), 80);
}
