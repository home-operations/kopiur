//! A Repository's kopia server: the UI, read-write and read-only.

use super::*;

/// A `Repository` with the kopia web-UI server enabled (no-auth `insecure` mode so
/// the UI is reachable without credentials through the apiserver Service proxy).
/// Object-store (MinIO) backed: the server connects over the network, so — unlike a
/// filesystem repo — it needs no ReadWriteMany repo volume (that path is covered by
/// the controller's reconcile-time RWX check + unit tests).
///
/// The password and backend keys deliberately live in SEPARATE Secrets — the #416
/// regression shape: a server injecting only the encryption Secret crashloops on
/// `repository connect` (missing `AWS_*` keys), so `server_exposes_repository_ui`
/// reaching a served UI IS the regression guard.
fn server_repository_json(name: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "s3": {
                "bucket": "kopiur-server-ui",
                "endpoint": "minio.kopiur-e2e.svc.cluster.local:9000",
                "region": "us-east-1",
                "tls": { "disableTls": true },
                "auth": { "secretRef": { "name": kopiur_e2e::consts::SECRET_S3_KEYS_ONLY, "namespace": E2E_NAMESPACE } }
            }},
            "encryption": {
                "passwordSecretRef": { "name": kopiur_e2e::consts::SECRET_KOPIA_PW_ONLY, "key": "KOPIA_PASSWORD" }
            },
            "create": { "enabled": true },
            "server": {
                "auth": { "insecure": { "acknowledgeInsecure": true } },
                "service": { "type": "ClusterIP" }
            }
        }
    })
}

/// A read-only-UI variant of [`server_repository_json`]: `spec.server.readOnly: true`
/// so the served kopia connection cannot mutate the repository. Distinct bucket/name
/// from the read-write fixture so the two server tests don't collide. Both secret
/// refs are pinned back to the SINGLE shared Secret — the base fixture is now the
/// split-secret (#416) shape, and this variant deliberately keeps the collapsed
/// single-`envFrom` layout covered.
fn server_readonly_repository_json(name: &str) -> serde_json::Value {
    let mut v = server_repository_json(name);
    v["spec"]["backend"]["s3"]["bucket"] = serde_json::json!("kopiur-server-ui-ro");
    v["spec"]["backend"]["s3"]["auth"]["secretRef"]["name"] =
        serde_json::json!(kopiur_e2e::consts::SECRET_S3_CREDS);
    v["spec"]["encryption"]["passwordSecretRef"]["name"] =
        serde_json::json!(kopiur_e2e::consts::SECRET_S3_CREDS);
    v["spec"]["server"]["readOnly"] = serde_json::json!(true);
    v
}

/// The kopia web-UI server scenario (`spec.server`): enabling it materializes an
/// owned Deployment + Service, the kopia server comes up serving its embedded UI
/// (proven by GETting the UI through the apiserver Service proxy), and disabling it
/// tears the objects back down.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn server_exposes_repository_ui() {
    use k8s_openapi::api::apps::v1::Deployment;
    use k8s_openapi::api::core::v1::Service;
    use kube::api::{Patch, PatchParams};

    let Some(world) = World::connect().await else {
        return;
    };
    // MinIO provides the S3 backend the server connects to (no RWX volume needed).
    world
        .ensure(&[Need::Minio])
        .await
        .expect("provision MinIO fixtures");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let deps: Api<Deployment> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let svcs: Api<Service> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let repo_name = "e2e-srv-repo";
    let object_name = "e2e-srv-repo-kopia-ui";

    // 1. Repository with spec.server becomes Ready and pins status.server.endpoint.
    repos
        .create(
            &PostParams::default(),
            &cr(server_repository_json(repo_name)),
        )
        .await
        .expect("create server Repository");
    wait_phase(&repos, repo_name, "Ready")
        .await
        .expect("server Repository should reach Ready");
    wait_until(
        "status.server.endpoint is pinned",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&repos, repo_name).await;
            let ep = s
                .get("server")
                .and_then(|sv| sv.get("endpoint"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            Ok((!ep.is_empty()).then_some(()))
        },
    )
    .await
    .expect("controller should pin status.server.endpoint");

    // 2. The owned Service exists and the Deployment becomes Available (the kopia
    //    server's TCP readiness probe passing proves it bound the listen port).
    svcs.get(object_name)
        .await
        .expect("server Service should exist");
    wait_deployment_available(&deps, object_name)
        .await
        .expect("server Deployment should become Available");

    // 3. The embedded HTML UI actually serves: GET it through the apiserver Service
    //    proxy (no-auth `insecure` mode). A non-empty 200 with a kopia marker proves
    //    the mover image's kopia is the UI-embedded build (`server start --ui`).
    let ui = wait_until(
        "kopia UI responds via the service proxy",
        default_timeout(),
        poll_interval(),
        || async {
            let path =
                format!("/api/v1/namespaces/{E2E_NAMESPACE}/services/{object_name}:http/proxy/");
            let req = http::Request::get(path).body(Vec::new()).unwrap();
            match client.request_text(req).await {
                Ok(body) if !body.is_empty() => Ok(Some(body)),
                // Server may still be warming up; keep polling.
                Ok(_) => Ok(None),
                Err(_) => Ok(None),
            }
        },
    )
    .await
    .expect("kopia UI should serve over HTTP through the service proxy");
    let lower = ui.to_lowercase();
    assert!(
        lower.contains("kopia") || lower.contains("<!doctype") || lower.contains("<html"),
        "proxied response should be the kopia web UI, got: {}",
        ui.chars().take(200).collect::<String>()
    );

    // 4. Disable the server (spec.server = null) → owned objects are torn down.
    repos
        .patch(
            repo_name,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({ "spec": { "server": serde_json::Value::Null } })),
        )
        .await
        .expect("disable server");
    wait_until(
        "server Deployment is removed after disable",
        default_timeout(),
        poll_interval(),
        || async {
            match deps.get_opt(object_name).await? {
                Some(_) => Ok(None),
                None => Ok(Some(())),
            }
        },
    )
    .await
    .expect("server Deployment should be deleted when spec.server is removed");

    // Cleanup.
    let _ = repos.delete(repo_name, &DeleteParams::default()).await;
}

/// Regression guard for `spec.server.readOnly`: the operator must connect the server
/// read-only end-to-end. Proves (a) the controller resolves+pins
/// `status.server.readOnly: true`, (b) it threads `readOnly: true` into the mover's
/// work-spec ConfigMap, and (c) the kopia server still **comes up and serves the UI**
/// against a read-only connection (the one behaviour that couldn't be unit-tested —
/// browse sessions connect read-only but never run `server start`). We assert the
/// operator-real signals rather than attempting an HTTP mutation through the proxy:
/// kopia's write API is CSRF/auth-gated, so a rejected write wouldn't isolate the
/// read-only cause. The read-only connect itself is unit-tested in the mover serve path.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn server_read_only_ui_connects_read_only() {
    use k8s_openapi::api::apps::v1::Deployment;
    use k8s_openapi::api::core::v1::{ConfigMap, Service};

    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio])
        .await
        .expect("provision MinIO fixtures");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let deps: Api<Deployment> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let svcs: Api<Service> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let cms: Api<ConfigMap> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let repo_name = "e2e-srv-ro-repo";
    let object_name = "e2e-srv-ro-repo-kopia-ui";

    // 1. Repository with spec.server.readOnly becomes Ready.
    repos
        .create(
            &PostParams::default(),
            &cr(server_readonly_repository_json(repo_name)),
        )
        .await
        .expect("create read-only server Repository");
    wait_phase(&repos, repo_name, "Ready")
        .await
        .expect("read-only server Repository should reach Ready");

    // 2. The controller pins the EFFECTIVE read-only state to status.server.readOnly.
    wait_until(
        "status.server.readOnly is pinned true",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&repos, repo_name).await;
            let ro = s
                .get("server")
                .and_then(|sv| sv.get("readOnly"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            Ok(ro.then_some(()))
        },
    )
    .await
    .expect("controller should pin status.server.readOnly: true");

    // 3. The mover work-spec ConfigMap carries readOnly: true (the contract that makes
    //    the serve entrypoint connect with --readonly).
    let cm = cms
        .get(object_name)
        .await
        .expect("server ConfigMap should exist");
    let spec_json = &cm.data.expect("ConfigMap has data")["server-spec.json"];
    let ws: serde_json::Value = serde_json::from_str(spec_json).expect("server-spec.json parses");
    assert_eq!(
        ws.get("readOnly").and_then(|v| v.as_bool()),
        Some(true),
        "work spec should instruct the mover to connect read-only: {ws}"
    );

    // 4. The server still serves the UI over a read-only connection (the real risk:
    //    kopia 0.23 `server start` had never been validated against a --readonly
    //    connect in our image). A non-empty 200 through the Service proxy proves it.
    svcs.get(object_name)
        .await
        .expect("server Service should exist");
    wait_deployment_available(&deps, object_name)
        .await
        .expect("read-only server Deployment should become Available");
    let ui = wait_until(
        "kopia UI responds via the service proxy (read-only)",
        default_timeout(),
        poll_interval(),
        || async {
            let path =
                format!("/api/v1/namespaces/{E2E_NAMESPACE}/services/{object_name}:http/proxy/");
            let req = http::Request::get(path).body(Vec::new()).unwrap();
            match client.request_text(req).await {
                Ok(body) if !body.is_empty() => Ok(Some(body)),
                Ok(_) | Err(_) => Ok(None),
            }
        },
    )
    .await
    .expect("read-only kopia UI should serve over HTTP through the service proxy");
    let lower = ui.to_lowercase();
    assert!(
        lower.contains("kopia") || lower.contains("<!doctype") || lower.contains("<html"),
        "proxied response should be the kopia web UI, got: {}",
        ui.chars().take(200).collect::<String>()
    );

    // Cleanup.
    let _ = repos.delete(repo_name, &DeleteParams::default()).await;
}
