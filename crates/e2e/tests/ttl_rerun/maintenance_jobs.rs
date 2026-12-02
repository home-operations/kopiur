//! A yielded maintenance slot is not respawned after its Job is TTL-reaped.

use super::*;

/// Assert no Job whose name starts with `prefix` exists at any point during
/// [`QUIET_WINDOW`] — for per-slot Job families whose exact slot suffix isn't
/// known up front (Maintenance). Pick a prefix no other Job in the namespace
/// shares (a repository's `<name>-discovery` is the classic collision).
async fn assert_no_job_with_prefix(jobs: &Api<Job>, prefix: &str, while_doing: &str) {
    let deadline = tokio::time::Instant::now() + QUIET_WINDOW;
    while tokio::time::Instant::now() < deadline {
        let list = jobs
            .list(&Default::default())
            .await
            .expect("list Jobs in the e2e namespace");
        if let Some(j) = list.items.iter().find(|j| j.name_any().starts_with(prefix)) {
            panic!(
                "TTL-rerun regression while {while_doing}: Job {} was re-created at {:?} \
                 after its predecessor was TTL-reaped",
                j.name_any(),
                j.metadata.creation_timestamp
            );
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

// ---------------------------------------------------------------------------
// 4. Maintenance: a yielded slot is handled — it must not respawn every TTL.
// ---------------------------------------------------------------------------

/// A repository created by a FOREIGN kopia writer is maintenance-owned by that
/// foreign identity; with `takeoverPolicy: Never` every kopiur maintenance run
/// *yields* (correct) — but a yield never advances `lastRunAt`, so on the buggy
/// code the same (year-old, first-ever) cron slot stayed due forever and a
/// fresh yield Job spawned after every TTL reap. The durable
/// `status.<mode>.lastHandledSlot` must keep the slot from re-firing, and the
/// CR must surface the yield-forever state as Ready=False (MaintenanceYielding)
/// instead of a misleading Ready=True.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn yielded_maintenance_slot_is_not_respawned_after_its_job_is_ttl_reaped() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio])
        .await
        .expect("provision MinIO fixtures");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let maints: Api<Maintenance> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // 1. Foreign writer creates the repo → kopia's maintenance owner is the
    //    foreign identity, exactly the live-cluster shape.
    run_seeder(
        &client,
        "e2e-ttl-maint-seed",
        &[
            SeedStep::WipeBucket {
                bucket: "kopiur-ttl-maint",
            },
            SeedStep::WriteFile {
                dir: "app",
                file: "data.txt",
                content: "foreign-owner-data",
            },
            SeedStep::CreateRepo {
                bucket: "kopiur-ttl-maint",
                username: "foreign",
                hostname: "elsewhere",
            },
            SeedStep::Snapshot { dir: "app" },
        ],
    )
    .await;

    // 2. Adopt it (create disabled, managed maintenance off — we drive an
    //    explicit Maintenance with takeoverPolicy=Never).
    let repo = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": "e2e-ttl-srepo", "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "s3": {
                "bucket": "kopiur-ttl-maint",
                "endpoint": consts::MINIO_ENDPOINT,
                "region": "us-east-1",
                "tls": { "disableTls": true },
                "auth": { "secretRef": { "name": consts::SECRET_S3_CREDS, "namespace": E2E_NAMESPACE } }
            }},
            "encryption": {
                "passwordSecretRef": { "name": consts::SECRET_S3_CREDS, "key": "KOPIA_PASSWORD" }
            },
            "create": { "enabled": false },
            "maintenance": { "enabled": false }
        }
    });
    recreate(&repos, &cr(repo)).await;
    wait_phase(&repos, "e2e-ttl-srepo", "Ready")
        .await
        .expect("adopted repository should reach Ready");

    // 3. Maintenance that must YIELD: foreign owner + takeoverPolicy=Never.
    //    Daily crons pinned ~12h away from NOW: the first-ever slots are due
    //    immediately (year-long lookback) and, once handled, the next slot is
    //    half a day out — no legitimately-due slot can fire during the quiet
    //    window no matter when this test runs (a fixed cron would flake when CI
    //    brackets the hard-coded time).
    let half_day_away = chrono::Utc::now() + chrono::Duration::hours(12);
    use chrono::Timelike;
    let quick_cron = format!("{} {} * * *", half_day_away.minute(), half_day_away.hour());
    let full_cron = format!(
        "{} {} * * *",
        (half_day_away.minute() + 30) % 60,
        half_day_away.hour()
    );
    let maint = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Maintenance",
        "metadata": { "name": "e2e-ttl-yield", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "e2e-ttl-srepo" },
            "schedule": {
                "quick": { "cron": quick_cron },
                "full": { "cron": full_cron }
            },
            "ownership": { "owner": "kopiur-e2e-ttl", "takeoverPolicy": "Never" },
            "mover": { "ttlSecondsAfterFinished": JOB_TTL_SECONDS }
        }
    });
    recreate(&maints, &cr(maint)).await;

    // 4. Both first-ever slots run (full first, then quick), each yields, and
    //    the controller records the durable handled marker for each.
    wait_until(
        "both modes record lastHandledAt",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&maints, "e2e-ttl-yield").await;
            let full = s.pointer("/full/lastHandledAt").is_some();
            let quick = s.pointer("/quick/lastHandledAt").is_some();
            Ok((full && quick).then_some(()))
        },
    )
    .await
    .expect("yielded slots must durably record lastHandledAt");

    // Leak guard (the "605 ConfigMaps" fix): a handled slot's work-spec
    // ConfigMap is deleted when the slot is recorded — the per-slot Jobs may
    // still be waiting on their TTL, but no ConfigMap may remain.
    let cms: Api<k8s_openapi::api::core::v1::ConfigMap> =
        Api::namespaced(client.clone(), E2E_NAMESPACE);
    wait_until(
        "handled maintenance slots' work-spec ConfigMaps reaped",
        default_timeout(),
        poll_interval(),
        || async {
            let list = cms.list(&Default::default()).await?;
            Ok(list
                .items
                .iter()
                .all(|c| !c.name_any().starts_with("e2e-ttl-yield-"))
                .then_some(()))
        },
    )
    .await
    .expect("handled maintenance slots must not leave work-spec ConfigMaps behind");

    // The mover recorded the yield, and the controller surfaces it as a real
    // health signal: maintenance is NOT running (GC/compaction is not
    // happening) — Ready=False / MaintenanceYielding with the remediation.
    let s = status_json(&maints, "e2e-ttl-yield").await;
    let lease = s
        .get("conditions")
        .and_then(|c| c.as_array())
        .and_then(|a| {
            a.iter()
                .find(|c| c.get("type").and_then(|t| t.as_str()) == Some("LeaseOwned"))
        })
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    assert_eq!(
        lease.get("status").and_then(|v| v.as_str()),
        Some("False"),
        "the yield must be recorded on LeaseOwned"
    );

    // 5. Wait for every per-slot Job to be TTL-reaped, then poke: on the buggy
    //    code each poke respawned the same year-old slot's yield Job.
    wait_until(
        "all maintenance Jobs TTL-reaped",
        default_timeout(),
        poll_interval(),
        || async {
            let list = jobs.list(&Default::default()).await?;
            Ok(list
                .items
                .iter()
                .all(|j| !j.name_any().starts_with("e2e-ttl-yield-"))
                .then_some(()))
        },
    )
    .await
    .expect("finished maintenance Jobs should be reaped by their TTL");

    poke(&maints, "e2e-ttl-yield", "1").await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    poke(&maints, "e2e-ttl-yield", "2").await;
    assert_no_job_with_prefix(
        &jobs,
        "e2e-ttl-yield-",
        "poking a Maintenance whose only due slots were already handled (yielded)",
    )
    .await;

    // 6. The yield-forever state stays visible: Ready=False, MaintenanceYielding.
    let s = status_json(&maints, "e2e-ttl-yield").await;
    let ready = s
        .get("conditions")
        .and_then(|c| c.as_array())
        .and_then(|a| {
            a.iter()
                .find(|c| c.get("type").and_then(|t| t.as_str()) == Some("Ready"))
        })
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    assert_eq!(
        ready.get("status").and_then(|v| v.as_str()),
        Some("False"),
        "a Maintenance that only ever yields must not report Ready=True"
    );
    assert_eq!(
        ready.get("reason").and_then(|v| v.as_str()),
        Some("MaintenanceYielding"),
        "the Ready degradation must name the yield-forever state"
    );
    assert!(
        ready
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("")
            .contains("takeoverPolicy=Force"),
        "the message must carry the remediation"
    );

    // Cleanup (the repo CR; the bucket is wiped by the next run's seeder).
    let _ = maints
        .delete("e2e-ttl-yield", &DeleteParams::default())
        .await;
    let _ = repos
        .delete("e2e-ttl-srepo", &DeleteParams::default())
        .await;
}
