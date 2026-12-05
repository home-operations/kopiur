//! Issue #830, end to end: a once-`Ready` S3 repository parked at terminal
//! `Failed` by a backend fault that has since cleared must come back on a fresh
//! `reverify-requested-at` token alone — no spec edit, no Secret edit, no
//! controller restart, no waiting out the discovery Job's one-hour TTL.
//!
//! The fault is an out-of-band MinIO change no Kubernetes object sees: the
//! repository gets its OWN MinIO user, and the test detaches that user's
//! `readwrite` policy (every S3 request then answers `Access Denied`, a
//! non-outage class that parks terminal on a bootstrapped repository, exactly
//! like the `Unknown` verdict in the report) and later re-attaches it. Only that
//! user is touched, so the rest of the shard's MinIO traffic is unaffected.
//!
//! Before the fix this scenario times out at the final `Ready` wait: the token
//! was honored only while `Ready`, so the parked repository re-read its own
//! failed discovery Job every pass until the TTL reaped it.

use super::*;

use kopiur_e2e::builders::{MinioUserOp, SeedStep};

const REPO: &str = "e2e-reverify-retry";
const BUCKET: &str = "kopiur-reverify-retry";
const CREDS: &str = "kopia-s3-reverify-creds";
const USER: &str = "reverifyuser";
const SECRET: &str = "reverify-secret-830";

fn s3_repository_json() -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": REPO, "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "s3": {
                "bucket": BUCKET,
                "endpoint": kopiur_e2e::consts::MINIO_ENDPOINT,
                "region": "us-east-1",
                "tls": { "disableTls": true },
                "auth": { "secretRef": { "name": CREDS, "namespace": E2E_NAMESPACE } }
            }},
            "encryption": { "passwordSecretRef": { "name": CREDS, "key": "KOPIA_PASSWORD" } },
            "create": { "enabled": true }
        }
    })
}

/// Run one `mc admin` step against this scenario's MinIO user.
async fn minio_user(client: &kube::Client, label: &str, op: MinioUserOp<'_>) {
    run_seeder(
        client,
        &format!("e2e-reverify-mc-{label}"),
        &[SeedStep::MinioUser { user: USER, op }],
    )
    .await;
}

/// Stamp the user's retry button: `kubectl annotate … reverify-requested-at=<now>`.
async fn stamp_reverify(api: &Api<Repository>) -> String {
    let token = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let body = serde_json::json!({ "metadata": { "annotations": {
        "kopiur.home-operations.com/reverify-requested-at": token,
    }}});
    api.patch(REPO, &PatchParams::default(), &Patch::Merge(&body))
        .await
        .expect("stamp reverify-requested-at");
    token
}

fn generation(repo: &Repository) -> Option<i64> {
    repo.metadata.generation
}

#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn issue_830_a_fresh_reverify_token_recovers_a_terminally_failed_repository() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Minio]).await.expect("provision MinIO");
    let client = world.client().clone();
    let api: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // Idempotent start: no repository left from an earlier attempt, an empty
    // bucket, and a fresh dedicated MinIO user holding `readwrite`.
    let _ = api.delete(REPO, &DeleteParams::default()).await;
    wait_until(
        "stale repository gone",
        default_timeout(),
        poll_interval(),
        || async { Ok(api.get_opt(REPO).await?.is_none().then_some(())) },
    )
    .await
    .expect("stale repository deleted");
    run_seeder(
        &client,
        "e2e-reverify-wipe",
        &[SeedStep::WipeBucket { bucket: BUCKET }],
    )
    .await;
    minio_user(&client, "create", MinioUserOp::Create { secret: SECRET }).await;
    kopiur_e2e::apply_secret(
        &client,
        E2E_NAMESPACE,
        CREDS,
        &[
            ("KOPIA_PASSWORD", kopiur_e2e::consts::KOPIA_PASSWORD),
            ("AWS_ACCESS_KEY_ID", USER),
            ("AWS_SECRET_ACCESS_KEY", SECRET),
        ],
    )
    .await
    .expect("apply the scenario's S3 credentials Secret");

    // 1. Bootstrap to Ready: `status.uniqueId` is pinned, so a later failure is
    //    a failure of a repository that HAS bootstrapped (the #830 shape).
    create_idempotent(&api, &cr(s3_repository_json()), "reverify-retry Repository").await;
    wait_phase(&api, REPO, "Ready")
        .await
        .expect("repository Ready");
    let gen_before = generation(&api.get(REPO).await.expect("get repo"));

    // 2. Break the backend out of band, then nudge a strict re-verify (what a
    //    failed backup's Snapshot does): it parks terminal `Failed`.
    minio_user(&client, "revoke", MinioUserOp::Revoke).await;
    stamp_reverify(&api).await;
    wait_phase(&api, REPO, "Failed")
        .await
        .expect("a strict re-verify against a revoked user parks terminal Failed");
    let status = status_json(&api, REPO).await;
    assert_eq!(
        condition_field(&status, "Stalled", "status").as_deref(),
        Some("True"),
        "terminal Failed is Stalled=True; status: {status}"
    );

    // 3. The backend recovers on its own. Nothing in Kubernetes changed, and the
    //    terminal park holds — it stays visible rather than flapping.
    minio_user(&client, "grant", MinioUserOp::Grant).await;
    tokio::time::sleep(std::time::Duration::from_secs(45)).await;
    let parked = status_json(&api, REPO).await;
    assert_eq!(
        parked.pointer("/phase").and_then(|p| p.as_str()),
        Some("Failed"),
        "without a new input the terminal park must hold; status: {parked}"
    );

    // 4. The fix: a fresh token — stamped AFTER the failure — is the retry button.
    //    One strict bootstrap runs and the repository is Ready again.
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let token = stamp_reverify(&api).await;
    wait_phase(&api, REPO, "Ready")
        .await
        .expect("a fresh reverify-requested-at token must recover the Failed repository (#830)");
    let healed = api.get(REPO).await.expect("get repo");
    assert_eq!(
        generation(&healed),
        gen_before,
        "recovered without any spec edit (generation unchanged)"
    );
    let healed_status = status_json(&api, REPO).await;
    assert_eq!(
        healed_status
            .pointer("/lastReverifyAt")
            .and_then(|t| t.as_str()),
        Some(token.as_str()),
        "the retry retired its token (one-shot); status: {healed_status}"
    );

    api.delete(REPO, &DeleteParams::default())
        .await
        .expect("delete repository");
}
