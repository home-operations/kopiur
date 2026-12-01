//! The global env backstop serializes across repositories.

use super::*;

// --- 4. the cluster-wide env backstop ------------------------------------------

const ENV_SUBPATH_A: &str = "conc-env-a";

const ENV_SUBPATH_B: &str = "conc-env-b";

/// `KOPIUR_MAX_CONCURRENT_JOBS=1` bounds the pool across DIFFERENT repositories
/// — the thing no per-repository cap can do, and the reason the backstop exists.
///
/// Two repositories, neither with a cap of its own, one backup each: with the
/// env set they must still serialize. The Deployment mutation follows the
/// `set_delete_job_cap` discipline (patch + rollout wait, restored on EVERY exit
/// path), and everything inside the window `?`-propagates so a failure can never
/// skip the restore and leave the cap on for the rest of the run.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn the_env_backstop_serializes_across_repositories() -> anyhow::Result<()> {
    let Some(world) = World::connect().await else {
        return Ok(());
    };
    world.ensure(&[Need::Filesystem]).await?;
    let client: Client = world.client().clone();

    const REPO_A: &str = "e2e-conc-env-a-repo";
    const REPO_B: &str = "e2e-conc-env-b-repo";
    const POLICY_A: &str = "e2e-conc-env-a-pol";
    const POLICY_B: &str = "e2e-conc-env-b-pol";
    const BACKUP_A: &str = "e2e-conc-env-a-1";
    const BACKUP_B: &str = "e2e-conc-env-b-1";

    // Provision both repositories UNCAPPED and outside the mutation window, so
    // the only thing serializing them can be the env backstop.
    ensure_capped_repo(&client, REPO_A, ENV_SUBPATH_A, None).await;
    ensure_capped_repo(&client, REPO_B, ENV_SUBPATH_B, None).await;
    ensure_policy(&client, POLICY_A, REPO_A).await;
    ensure_policy(&client, POLICY_B, REPO_B).await;

    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // Guard the SET as `mass_deletion` does: if the patch landed but the rollout
    // wait then errored, the cap is already "1" and the restore below MUST run.
    let set_result = set_global_job_cap(&client, "1").await;

    let body: anyhow::Result<()> = async {
        if set_result.is_err() {
            return Ok(());
        }
        let config = SlowMover::new(BACKUP_DELAY).ops(&[MoverOp::Snapshot]);
        with_slow_mover_config(&world, config, || async {
            create_backup(&backups, BACKUP_A, POLICY_A).await;
            create_backup(&backups, BACKUP_B, POLICY_B).await;

            let mut saw_queued = false;
            let deadline = Instant::now() + Duration::from_secs(420);
            loop {
                let live = live_jobs(&jobs, &[BACKUP_A, BACKUP_B]).await?;
                anyhow::ensure!(
                    live <= 1,
                    "KOPIUR_MAX_CONCURRENT_JOBS=1 violated: {live} live mover Jobs \
                     across two DIFFERENT repositories"
                );
                for n in [BACKUP_A, BACKUP_B] {
                    if slot_condition_status(&backups, n).await.as_deref() == Some("False") {
                        saw_queued = true;
                    }
                }
                let mut all_done = true;
                for n in [BACKUP_A, BACKUP_B] {
                    let phase = status_json(&backups, n).await["phase"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    anyhow::ensure!(phase != "Failed", "{n} failed under the env backstop");
                    all_done &= phase == "Succeeded";
                }
                if all_done {
                    break;
                }
                anyhow::ensure!(
                    Instant::now() < deadline,
                    "backups under the env backstop did not both drain in time"
                );
                tokio::time::sleep(INVARIANT_POLL).await;
            }
            anyhow::ensure!(
                saw_queued,
                "one of the two cross-repository backups MUST have surfaced \
                 {SLOT_CONDITION}=False under the backstop"
            );
            Ok(())
        })
        .await
    }
    .await;

    // ALWAYS restore the chart default (uncapped) + rollout wait.
    let restore = set_global_job_cap(&client, "0").await;

    set_result?;
    body?;
    restore?;

    assert_real_snapshot(&backups, BACKUP_A).await?;
    assert_real_snapshot(&backups, BACKUP_B).await?;
    cleanup(
        &client,
        &[REPO_A, REPO_B],
        &[POLICY_A, POLICY_B],
        &[BACKUP_A, BACKUP_B],
    )
    .await;
    Ok(())
}
