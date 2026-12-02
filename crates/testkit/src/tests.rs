use super::*;

use kube::core::DynamicObject;

fn api_resource() -> kube::core::ApiResource {
    kube::core::ApiResource {
        group: String::new(),
        version: "v1".into(),
        api_version: "v1".into(),
        kind: "ConfigMap".into(),
        plural: "configmaps".into(),
    }
}

fn configmap(name: &str) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": { "name": name, "namespace": "team-a" },
    })
}

fn api(client: Client) -> kube::Api<DynamicObject> {
    kube::Api::namespaced_with(client, "team-a", &api_resource())
}

#[tokio::test]
async fn logging_client_logs_and_replies() {
    let log = RequestLog::default();
    let client = logging_client(
        log.clone(),
        StatusCode::OK,
        configmap("cm"),
        "default",
        LogFormat::Path,
    );
    let got = api(client).get("cm").await.expect("200 decodes");
    assert_eq!(got.metadata.name.as_deref(), Some("cm"));
    assert_eq!(
        *log.lock().unwrap(),
        vec!["/api/v1/namespaces/team-a/configmaps/cm".to_string()]
    );
}

#[tokio::test]
async fn logging_client_method_path_format_prefixes_the_method() {
    let log = RequestLog::default();
    let client = logging_client(
        log.clone(),
        StatusCode::NOT_FOUND,
        not_found_body(),
        "default",
        LogFormat::MethodPath,
    );
    let got = api(client).get_opt("cm").await.expect("404 is Ok(None)");
    assert!(got.is_none());
    assert_eq!(
        *log.lock().unwrap(),
        vec!["GET /api/v1/namespaces/team-a/configmaps/cm".to_string()]
    );
}

#[tokio::test]
async fn path_client_routes_by_fragment_and_defaults_to_an_empty_list() {
    let client = path_client(vec![("/configmaps/a", configmap("a"))], "default");
    let got = api(client.clone()).get("a").await.expect("routed");
    assert_eq!(got.metadata.name.as_deref(), Some("a"));
    let list = api(client)
        .list(&Default::default())
        .await
        .expect("empty list");
    assert!(list.items.is_empty());
}

#[tokio::test]
async fn json_client_answers_every_request_with_the_body() {
    let client = json_client(configmap("same"), "default");
    for name in ["x", "y"] {
        let got = api(client.clone()).get(name).await.expect("200");
        assert_eq!(got.metadata.name.as_deref(), Some("same"));
    }
}

#[tokio::test]
async fn status_client_surfaces_an_api_error_with_code_and_reason() {
    let err = api(status_client(403, "Forbidden", "default"))
        .get("cm")
        .await
        .expect_err("403 is an error");
    match err {
        kube::Error::Api(s) => {
            assert_eq!(s.code, 403);
            assert_eq!(s.reason, "Forbidden");
            assert!(s.message.ends_with(" Forbidden"), "{}", s.message);
        }
        other => panic!("expected an Api error, got {other:?}"),
    }
}

#[test]
fn api_error_carries_code_reason_and_message() {
    match api_error(409, "Conflict", "boom") {
        kube::Error::Api(s) => {
            assert_eq!(
                (s.code, s.reason.as_str(), s.message.as_str()),
                (409, "Conflict", "boom")
            );
        }
        other => panic!("expected an Api error, got {other:?}"),
    }
}
