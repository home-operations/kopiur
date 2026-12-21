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

#[tokio::test]
async fn routed_client_decodes_the_request_and_answers_the_route() {
    let seen: Arc<Mutex<Vec<SeenRequest>>> = Arc::default();
    let log = Arc::clone(&seen);
    let client = routed_client("default", move |req| {
        log.lock().unwrap().push(req.clone());
        match req.method.as_str() {
            "POST" => (StatusCode::CREATED, req.body.clone()),
            _ => (StatusCode::NOT_FOUND, not_found_body()),
        }
    });
    let created = api(client.clone())
        .create(
            &Default::default(),
            &serde_json::from_value(configmap("cm")).unwrap(),
        )
        .await
        .expect("201 echoes the body");
    assert_eq!(created.metadata.name.as_deref(), Some("cm"));
    assert!(api(client).get_opt("cm").await.expect("404").is_none());
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].body["metadata"]["name"], "cm");
    assert_eq!(
        (
            seen[1].method.as_str(),
            seen[1].path.as_str(),
            &seen[1].body
        ),
        (
            "GET",
            "/api/v1/namespaces/team-a/configmaps/cm",
            &Value::Null
        )
    );
}

#[test]
fn job_list_body_wraps_its_items() {
    let body = job_list_body(&[json!({ "metadata": { "name": "j" } })]);
    assert_eq!(body["kind"], "JobList");
    assert_eq!(body["items"][0]["metadata"]["name"], "j");
}

#[test]
fn label_values_of_63_chars_fit() {
    assert_label_values_fit(&std::collections::BTreeMap::from([(
        "k".to_string(),
        "v".repeat(63),
    )]));
}

#[test]
#[should_panic(expected = "k=")]
fn a_64_char_label_value_does_not_fit() {
    assert_label_values_fit(&std::collections::BTreeMap::from([(
        "k".to_string(),
        "v".repeat(64),
    )]));
}

#[tokio::test]
async fn routed_client_hands_the_router_the_raw_query() {
    let seen: Arc<Mutex<Vec<SeenRequest>>> = Arc::default();
    let log = seen.clone();
    let client = routed_client("team-a", move |req| {
        log.lock().unwrap().push(req.clone());
        (StatusCode::OK, json!({ "items": [] }))
    });
    let api: kube::Api<k8s_openapi::api::core::v1::ConfigMap> =
        kube::Api::namespaced(client, "team-a");
    api.list(&kube::api::ListParams::default().labels("app.kubernetes.io/name=x,tier=db"))
        .await
        .expect("list");
    let seen = seen.lock().unwrap();
    assert!(
        seen[0]
            .query
            .contains("labelSelector=app.kubernetes.io%2Fname%3Dx%2Ctier%3Ddb"),
        "the raw query stays percent-encoded: {}",
        seen[0].query
    );
    assert_eq!(
        seen[0].query_param("labelSelector").as_deref(),
        Some("app.kubernetes.io/name=x,tier=db")
    );
    assert_eq!(seen[0].query_param("absent"), None);
}

#[test]
fn query_params_are_percent_decoded_in_order() {
    assert_eq!(
        query_params("&labelSelector=a%2Fb%3Dc%2Cd%3De&limit=5&flag&q=x+y%20z"),
        [
            ("labelSelector".to_string(), "a/b=c,d=e".to_string()),
            ("limit".to_string(), "5".to_string()),
            ("flag".to_string(), String::new()),
            ("q".to_string(), "x y z".to_string()),
        ]
    );
    assert!(query_params("").is_empty());
    // A malformed escape is kept as written.
    assert_eq!(
        query_params("k=100%"),
        [("k".to_string(), "100%".to_string())]
    );
    assert_eq!(
        query_params("k=%zz"),
        [("k".to_string(), "%zz".to_string())]
    );
}

#[test]
fn invalid_bodies_carry_field_causes_only_when_given_fields() {
    let with = invalid_error("too long", &["metadata.labels"]);
    let kube::Error::Api(status) = &with else {
        panic!("an Api error: {with:?}");
    };
    assert_eq!((status.code, status.reason.as_str()), (422, "Invalid"));
    let causes = &status.details.as_ref().expect("details").causes;
    assert_eq!(causes.len(), 1);
    assert_eq!(causes[0].field, "metadata.labels");

    let kube::Error::Api(policy) = invalid_error("denied by policy", &[]) else {
        panic!("an Api error");
    };
    assert_eq!((policy.code, policy.reason.as_str()), (422, "Invalid"));
    assert!(
        policy.details.is_none(),
        "an admission denial has no causes"
    );
    assert_eq!(status_body(403, "Forbidden", "no")["code"], 403);
}
