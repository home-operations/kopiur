//! `kubectl kopiur` suspend / resume and `snapshots list`.

use super::*;

const SCHEDULE: &str = "e2e-cli-sched";

/// Created SUSPENDED so the first cron slot can't race the test: the
/// resume→fire and suspend→stop transitions are then both driven by the CLI.
fn schedule_json() -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotSchedule",
        "metadata": { "name": SCHEDULE, "namespace": E2E_NAMESPACE },
        "spec": {
            "policyRef": { "name": POLICY },
            "schedule": { "cron": "* * * * *", "runOnCreate": false, "suspend": true }
        }
    })
}

/// SCHEDULED snapshots produced from our policy. Origin-filtered so the
/// `snapshot now` test's manual snapshots (same config label) never leak into
/// the schedule-firing assertions.
async fn policy_snapshots(api: &Api<Snapshot>) -> Vec<Snapshot> {
    api.list(&ListParams::default().labels(&format!(
        "{}={POLICY},{}=scheduled",
        kopiur_api::consts::CONFIG_LABEL,
        kopiur_api::consts::ORIGIN_LABEL
    )))
    .await
    .expect("list snapshots")
    .items
}

/// The schedule's suspend value as the cluster sees it.
async fn schedule_suspended(api: &Api<SnapshotSchedule>) -> bool {
    api.get(SCHEDULE)
        .await
        .expect("get SnapshotSchedule")
        .spec
        .schedule
        .suspend
}

#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn cli_suspend_resume_and_snapshots_list() {
    let Some(world) = World::connect().await else {
        return;
    };
    // Minio for the S3 repository; Filesystem for the `e2e-src` source PVC the
    // policy snapshots (it is NOT part of the Minio fixtures).
    world
        .ensure(&[Need::Minio, Need::Filesystem])
        .await
        .expect("provision MinIO + buckets + source PVC");
    let client = world.client().clone();
    let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let snapshots: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // --- Fixture: S3 repository (Ready), policy, and a SUSPENDED every-minute schedule.
    // Recreate-from-scratch so a rerun on a reused cluster (killed harness)
    // starts clean: no stale schedule, no leftover scheduled Snapshots.
    ensure_cli_fixtures(&client).await;
    delete_and_wait_gone(&schedules, SCHEDULE).await;
    for snap in policy_snapshots(&snapshots).await {
        delete_and_wait_gone(&snapshots, &snap.metadata.name.clone().unwrap_or_default()).await;
    }
    schedules
        .create(&PostParams::default(), &cr(schedule_json()))
        .await
        .expect("create SnapshotSchedule");

    // --- suspend on an already-suspended schedule is an idempotent no-op.
    let out = run_cli(&["-n", E2E_NAMESPACE, "suspend", "schedule", SCHEDULE]);
    assert!(out.success, "suspend failed: stderr={}", out.stderr);
    assert!(
        out.stdout.contains("unchanged (already suspended)"),
        "expected idempotent no-op message, got: {}",
        out.stdout
    );

    // --- While suspended, the every-minute cron must NOT fire.
    tokio::time::sleep(Duration::from_secs(75)).await;
    let fired = policy_snapshots(&snapshots).await;
    assert!(
        fired.is_empty(),
        "suspended schedule must not create Snapshots, found: {:?}",
        fired
            .iter()
            .map(|s| s.metadata.name.clone())
            .collect::<Vec<_>>()
    );

    // --- CLI resume (true→false transition) makes the schedule fire.
    let out = run_cli(&["-n", E2E_NAMESPACE, "resume", "schedule", SCHEDULE]);
    assert!(out.success, "resume failed: stderr={}", out.stderr);
    assert!(
        out.stdout.contains(&format!(
            "snapshotschedule.kopiur.home-operations.com/{SCHEDULE} resumed"
        )),
        "unexpected resume output: {}",
        out.stdout
    );
    assert!(
        !schedule_suspended(&schedules).await,
        "spec must be unsuspended"
    );

    let snap_name = wait_until(
        "resumed schedule creates a scheduled Snapshot",
        default_timeout(),
        poll_interval(),
        || async {
            let items = policy_snapshots(&snapshots).await;
            Ok(items.first().and_then(|s| s.metadata.name.clone()))
        },
    )
    .await
    .expect("schedule should fire after resume");
    wait_phase(&snapshots, &snap_name, "Succeeded")
        .await
        .expect("scheduled Snapshot should succeed");

    // --- snapshots list: table content for the real, succeeded snapshot.
    let out = run_cli(&["-n", E2E_NAMESPACE, "snapshots", "list"]);
    assert!(out.success, "snapshots list failed: stderr={}", out.stderr);
    let table = &out.stdout;
    assert!(
        table.lines().next().unwrap_or("").starts_with("NAME"),
        "missing header: {table}"
    );
    let row = table
        .lines()
        .find(|l| l.starts_with(&snap_name))
        .unwrap_or_else(|| panic!("snapshot {snap_name} not in table:\n{table}"));
    assert!(row.contains(POLICY), "POLICY column missing: {row}");
    assert!(row.contains("scheduled"), "ORIGIN column missing: {row}");
    assert!(row.contains("Succeeded"), "PHASE column missing: {row}");
    assert!(
        !row.contains(" -  - "),
        "SIZE/FILES should be populated from real kopia stats: {row}"
    );

    // --- filters: --policy and --origin narrow server-side via labels.
    let out = run_cli(&["-n", E2E_NAMESPACE, "snapshots", "list", "--policy", POLICY]);
    assert!(
        out.stdout.contains(&snap_name),
        "--policy should match: {}",
        out.stdout
    );
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "snapshots",
        "list",
        "--policy",
        "no-such-policy",
    ]);
    assert!(
        out.stdout.contains("No snapshots found"),
        "non-matching --policy should list nothing: {}",
        out.stdout
    );
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "snapshots",
        "list",
        "--origin",
        "discovered",
    ]);
    assert!(
        !out.stdout.contains(&snap_name),
        "--origin discovered must exclude a scheduled snapshot: {}",
        out.stdout
    );

    // --- --repository matches a PRODUCED snapshot through status.resolved.repository.
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "snapshots",
        "list",
        "--repository",
        REPO,
    ]);
    assert!(
        out.stdout.contains(&snap_name),
        "--repository should match via resolved ref: {}",
        out.stdout
    );

    // --- output formats: -o name and -o json (machine-readable, verbatim CRs).
    let out = run_cli(&["-n", E2E_NAMESPACE, "snapshots", "list", "-o", "name"]);
    assert!(
        out.stdout
            .contains(&format!("snapshot.kopiur.home-operations.com/{snap_name}")),
        "-o name format: {}",
        out.stdout
    );
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "snapshots",
        "list",
        "-o",
        "json",
        "--policy",
        POLICY,
    ]);
    let parsed: serde_json::Value =
        serde_json::from_str(&out.stdout).expect("-o json emits valid JSON");
    assert_eq!(parsed["kind"], "List");
    let id = parsed["items"][0]["status"]["snapshot"]["kopiaSnapshotID"]
        .as_str()
        .unwrap_or_default();
    assert!(
        !id.is_empty(),
        "items carry the real kopia snapshot id: {parsed}"
    );

    // --- CLI suspend (false→true transition) stops further firing.
    let out = run_cli(&["-n", E2E_NAMESPACE, "suspend", "schedule", SCHEDULE]);
    assert!(out.success, "suspend failed: stderr={}", out.stderr);
    assert!(
        out.stdout.contains(&format!(
            "snapshotschedule.kopiur.home-operations.com/{SCHEDULE} suspended"
        )),
        "unexpected suspend output: {}",
        out.stdout
    );
    assert!(
        schedule_suspended(&schedules).await,
        "spec must be suspended"
    );
    // Settle, then baseline: nothing new may fire for the next ~75s.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let baseline = policy_snapshots(&snapshots).await.len();
    tokio::time::sleep(Duration::from_secs(75)).await;
    let after = policy_snapshots(&snapshots).await.len();
    assert_eq!(
        baseline, after,
        "suspended schedule must not create new Snapshots"
    );

    // --- Error path: -A makes no sense for a single-object command.
    let out = run_cli(&["-A", "suspend", "schedule", SCHEDULE]);
    assert!(!out.success, "-A must be rejected for suspend");
    assert!(
        out.stderr.contains("drop -A and pass -n"),
        "stderr should explain the -A rejection: {}",
        out.stderr
    );

    // --- Error path: a missing schedule exits non-zero with what/why/fix.
    let out = run_cli(&["-n", E2E_NAMESPACE, "suspend", "schedule", "does-not-exist"]);
    assert!(!out.success, "missing object must fail");
    assert_eq!(out.code, Some(1));
    assert!(
        out.stderr.contains("\"does-not-exist\" not found"),
        "stderr should say what failed: {}",
        out.stderr
    );
    assert!(
        out.stderr.contains("kubectl get snapshotschedules"),
        "stderr should say how to fix: {}",
        out.stderr
    );
}
