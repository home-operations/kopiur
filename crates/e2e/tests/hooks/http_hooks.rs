//! `httpRequest` hooks: the request body and custom headers reach the receiver.

use super::*;

/// `httpRequest` post-hook: a PUT (with URL userinfo → Basic auth) lands on an
/// in-cluster receiver (the WebDAV fixture), verified by reading the resource back.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn http_request_post_hook_hits_in_cluster_receiver() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem, Need::WebDav])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    let src = "e2e-hooks-src-http";
    ensure_hooks_world(&client, src).await;

    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let mark_url = format!(
        "http://{}:{}@webdav.{}.svc.cluster.local/e2e-hook-mark.txt",
        consts::WEBDAV_USER,
        consts::WEBDAV_PASSWORD,
        E2E_NAMESPACE,
    );
    let cfg = snapshot_policy_json(
        E2E_NAMESPACE,
        "e2e-hooks-http-cfg",
        "Repository",
        REPO,
        serde_json::json!({
            "sources": [ { "pvc": { "name": src } } ],
            "hooks": { "afterSnapshot": [ { "httpRequest": {
                "url": mark_url,
                "method": "PUT",
                "body": "fired",
                "timeout": "30s"
            } } ] }
        }),
    );
    let _ = configs.create(&PostParams::default(), &cr(cfg)).await;

    let backup = "e2e-hooks-http";
    let _ = backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                backup,
                "e2e-hooks-http-cfg",
                serde_json::json!({}),
            )),
        )
        .await;
    wait_phase(&backups, backup, "Succeeded")
        .await
        .expect("Snapshot with an httpRequest post-hook should succeed");
    // `phase: Succeeded` is the mover's terminal stamp; the post-hook runs in the
    // controller's FOLLOW-UP reconcile and stamps `hooks.postCompletedAt` a beat
    // later (debounced). Poll for the stamp rather than reading status once right
    // after `wait_phase` — that races the post-hook reconcile and sees no `hooks`
    // block at all. Regression: the controller debounce widened the gap until the
    // race was lost every run.
    wait_until(
        "snapshot stamps hooks.postCompletedAt after the post-hook reconcile",
        default_timeout(),
        poll_interval(),
        || {
            let backups = backups.clone();
            async move {
                let s = status_json(&backups, backup).await;
                Ok(s.pointer("/hooks/postCompletedAt")
                    .and_then(|v| v.as_str())
                    .is_some_and(|t| !t.is_empty())
                    .then_some(s))
            }
        },
    )
    .await
    .expect("status.hooks.postCompletedAt must be stamped after a Succeeded post-hook snapshot");

    // The receiver got the PUT: read the resource back (busybox wget honors
    // URL userinfo for Basic auth) and check the body.
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let verifier = "e2e-hooks-http-verify";
    if pods.get_opt(verifier).await.ok().flatten().is_none() {
        let script = format!("wget -q -O - {mark_url} | grep -q fired");
        let pod = builders::one_shot_pod(E2E_NAMESPACE, verifier, &["sh", "-c", &script], &[]);
        let _ = pods.create(&PostParams::default(), &pod).await;
    }
    wait::pod_succeeded(&client, E2E_NAMESPACE, verifier)
        .await
        .expect("the httpRequest post-hook's PUT must have landed on the receiver");
    let _ = pods.delete(verifier, &DeleteParams::default()).await;
}

/// `httpRequest` hook headers reach the receiver (#290): the WebDAV fixture can't
/// prove this (Apache mod_dav neither persists a PUT's `Content-Type` nor logs
/// arbitrary request headers), so this stands up the `Need::HttpEcho` receiver —
/// which logs every request's headers as one JSON object on stdout — and asserts
/// both the `Content-Type` and a custom marker header show up in the pod logs.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn http_request_hook_sends_custom_headers() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem, Need::HttpEcho])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    let src = "e2e-hooks-src-hdr";
    ensure_hooks_world(&client, src).await;

    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let marker = "kopiur-e2e-hdr-290";
    let cfg = snapshot_policy_json(
        E2E_NAMESPACE,
        "e2e-hooks-hdr-cfg",
        "Repository",
        REPO,
        serde_json::json!({
            "sources": [ { "pvc": { "name": src } } ],
            "hooks": { "afterSnapshot": [ { "httpRequest": {
                "url": consts::HTTP_ECHO_URL,
                "method": "POST",
                "body": "{\"event\":\"done\"}",
                "headers": [
                    { "name": "Content-Type", "value": "application/json" },
                    { "name": "X-Kopiur-E2e", "value": marker }
                ],
                "timeout": "30s"
            } } ] }
        }),
    );
    let _ = configs.create(&PostParams::default(), &cr(cfg)).await;

    let backup = "e2e-hooks-hdr";
    let _ = backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                backup,
                "e2e-hooks-hdr-cfg",
                serde_json::json!({}),
            )),
        )
        .await;
    wait_phase(&backups, backup, "Succeeded")
        .await
        .expect("Snapshot with a header-carrying httpRequest post-hook should succeed");
    // Same debounce race as the sibling test: the post-hook fires in the
    // controller's FOLLOW-UP reconcile and stamps `hooks.postCompletedAt` a beat
    // after the mover's terminal `Succeeded`. Poll for the stamp so we don't read
    // status before the post-hook reconcile has landed.
    wait_until(
        "snapshot stamps hooks.postCompletedAt after the post-hook reconcile",
        default_timeout(),
        poll_interval(),
        || {
            let backups = backups.clone();
            async move {
                let s = status_json(&backups, backup).await;
                Ok(s.pointer("/hooks/postCompletedAt")
                    .and_then(|v| v.as_str())
                    .is_some_and(|t| !t.is_empty())
                    .then_some(s))
            }
        },
    )
    .await
    .expect("status.hooks.postCompletedAt must be stamped after a Succeeded post-hook snapshot");

    // The echo pod logs one pretty-printed JSON object per request; node's http
    // server lowercases header names, so the hook's `Content-Type`/`X-Kopiur-E2e`
    // appear as `content-type`/`x-kopiur-e2e`. Poll the logs until BOTH the custom
    // marker and `application/json` land — proving the controller actually sent the
    // hook's `headers`, not just reached the URL. The marker header is the real
    // regression guard; the content-type check is matched loosely (bare substring,
    // not the exact `"content-type": "application/json"` pair) so it can't break on
    // the echo image's JSON pretty-print spacing.
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    wait_until(
        "echo receiver logged the hook's headers",
        default_timeout(),
        poll_interval(),
        || {
            let pods = pods.clone();
            async move {
                let list = pods
                    .list(&ListParams::default().labels("app=http-echo"))
                    .await?;
                let Some(name) = list.items.first().and_then(|p| p.metadata.name.clone()) else {
                    return Ok(None);
                };
                let logs = pods
                    .logs(&name, &LogParams::default())
                    .await
                    .unwrap_or_default();
                Ok((logs.contains(marker) && logs.contains("application/json")).then_some(()))
            }
        },
    )
    .await
    .expect("both the custom marker header and Content-Type must have reached the receiver");
}
