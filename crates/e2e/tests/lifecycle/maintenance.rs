//! Maintenance: the lease, the default-managed Maintenance CR and its metrics.

use super::*;

/// A `Maintenance` (always namespaced) referencing a repository of the given
/// `repo_kind` (`Repository`/`ClusterRepository`) and `repo_name`. `Force`
/// takeover so it claims the lease without waiting on another holder.
fn maintenance_json(name: &str, repo_kind: &str, repo_name: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Maintenance",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": repo_kind, "name": repo_name },
            "schedule": {
                "quick": { "cron": "*/5 * * * *" },
                "full": { "cron": "0 3 * * 0" }
            },
            "ownership": { "owner": "kopiur-e2e", "takeoverPolicy": "Force" }
        }
    })
}

/// A Maintenance claims the repository lease.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn maintenance_claims_lease() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let maints: Api<Maintenance> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = repos
        .create(&PostParams::default(), &cr(repository_json("e2e-repo")))
        .await;

    let maint = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Maintenance",
        "metadata": { "name": "e2e-maint", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": "e2e-repo" },
            "schedule": {
                "quick": { "cron": "*/5 * * * *" },
                "full": { "cron": "0 3 * * 0" }
            },
            "ownership": { "owner": "kopiur-e2e", "takeoverPolicy": "Force" }
        }
    });
    maints
        .create(&PostParams::default(), &cr::<Maintenance>(maint))
        .await
        .expect("create Maintenance");

    wait_until(
        "Maintenance claims the lease",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&maints, "e2e-maint").await;
            let claimed = s
                .get("ownership")
                .and_then(|o| o.get("owner"))
                .and_then(|v| v.as_str())
                .map(|o| !o.is_empty())
                .unwrap_or(false);
            Ok(claimed.then_some(()))
        },
    )
    .await
    .expect("Maintenance should claim the lease");

    // kstatus consistency guard: once the repository is Ready and the lease is
    // claimed, the controller heals Maintenance `Ready=True` (set_ready_if_changed,
    // §2). That heal is a SEPARATE status write from the lease/run bookkeeping, so
    // gate on the healed condition rather than asserting it right after the lease
    // claim — same two-pass heal discipline as the restore/snapshot/replication
    // guards (docs/src/content/docs/dev/watch-and-reconcile.md, "Two-pass terminal heal").
    wait_condition(&maints, "e2e-maint", "Ready", "True")
        .await
        .expect("a Maintenance whose repository is Ready must heal kstatus Ready=True");

    // #871 (PR #876 review): the run that claimed the lease SUCCEEDED, and its
    // outcome must be folded even though the mover bumps `lastRunAt` before
    // its Job completes (moving the due slot past the finished Job). Before
    // the fix `LastRunSucceeded` stayed `Unknown` forever and no `lastOutcome`
    // was ever written.
    wait_condition(&maints, "e2e-maint", "LastRunSucceeded", "True")
        .await
        .expect("a successful maintenance run must report LastRunSucceeded=True");
    // `wait_condition` returns the matched condition, not the status.
    let s = status_json(&maints, "e2e-maint").await;
    let outcome = |mode: &str| {
        s.get(mode)
            .and_then(|m| m.get("lastOutcome"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    assert!(
        [outcome("quick"), outcome("full")]
            .iter()
            .any(|o| o.as_deref() == Some("Succeeded")),
        "status.quick/full.lastOutcome must record the success: {s}"
    );
}

/// Default-managed maintenance (ADR §3.7): a `Repository` with no
/// `spec.maintenance` (default-on) gets an operator-*owned* `Maintenance` created
/// for it — same name as the repo, an `ownerReference` back to it, and the default
/// schedule — and the repo reports `MaintenanceConfigured=True`. Replaces the old
/// "warn when no Maintenance references the repo" behavior.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn repository_default_creates_managed_maintenance() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let maints: Api<Maintenance> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let repo = "e2e-defmaint-repo";
    let _ = repos
        .create(&PostParams::default(), &cr(repository_json(repo)))
        .await;
    wait_phase(&repos, repo, "Ready")
        .await
        .expect("Repository should reach Ready");

    // The operator creates a Maintenance named after the repo, owned by it.
    let m = wait_managed_maintenance(&maints, repo, "Repository")
        .await
        .expect("operator should create an owned Maintenance for the repo");
    let mv = serde_json::to_value(&m).unwrap_or_default();
    assert_eq!(
        mv.pointer("/spec/schedule/quick/cron")
            .and_then(|v| v.as_str()),
        Some("0 */6 * * *"),
        "managed Maintenance should carry the default quick schedule: {mv}"
    );
    assert_eq!(
        mv.pointer("/spec/repository/name").and_then(|v| v.as_str()),
        Some(repo)
    );
    wait_condition(&repos, repo, "MaintenanceConfigured", "True")
        .await
        .expect("repo with default-managed maintenance should be MaintenanceConfigured=True");
}

/// Opting out: patching `spec.maintenance.enabled: false` removes the
/// operator-managed `Maintenance` and flips the condition to `False` (reason
/// `MaintenanceDisabled`, a deliberate opt-out — no Warning event).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn disabling_maintenance_removes_managed() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let maints: Api<Maintenance> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let repo = "e2e-optout-repo";
    let _ = repos
        .create(&PostParams::default(), &cr(repository_json(repo)))
        .await;
    wait_phase(&repos, repo, "Ready")
        .await
        .expect("Repository should reach Ready");
    wait_managed_maintenance(&maints, repo, "Repository")
        .await
        .expect("managed Maintenance should exist before opt-out");

    // Opt out.
    let patch = serde_json::json!({ "spec": { "maintenance": { "enabled": false } } });
    repos
        .patch(repo, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .expect("patch spec.maintenance.enabled=false");

    // The managed Maintenance is removed and the condition reports disabled.
    wait_until(
        "managed Maintenance removed after opt-out",
        default_timeout(),
        poll_interval(),
        || async {
            match maints.get_opt(repo).await? {
                Some(_) => Ok(None),
                None => Ok(Some(())),
            }
        },
    )
    .await
    .expect("operator should delete the managed Maintenance when disabled");
    wait_condition(&repos, repo, "MaintenanceConfigured", "False")
        .await
        .expect("disabled repo should report MaintenanceConfigured=False");
}

/// Foreign precedence: a user-authored `Maintenance` for a repository means the
/// operator must NOT create a duplicate managed one (named after the repo), and
/// the repo reports `MaintenanceConfigured=True`. Disabling `spec.maintenance`
/// must still leave the user's `Maintenance` untouched.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn external_maintenance_is_not_duplicated() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let maints: Api<Maintenance> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let repo = "e2e-foreign-repo";
    let foreign = "e2e-foreign-maint";
    // Author the user's Maintenance first.
    maints
        .create(
            &PostParams::default(),
            &cr::<Maintenance>(maintenance_json(foreign, "Repository", repo)),
        )
        .await
        .expect("create user Maintenance");
    let _ = repos
        .create(&PostParams::default(), &cr(repository_json(repo)))
        .await;
    wait_phase(&repos, repo, "Ready")
        .await
        .expect("Repository should reach Ready");

    // Covered by the user's Maintenance.
    wait_condition(&repos, repo, "MaintenanceConfigured", "True")
        .await
        .expect("repo covered by an external Maintenance should be True");

    // The operator must NOT have created a managed Maintenance named after the repo.
    tokio::time::sleep(Duration::from_secs(15)).await;
    assert!(
        maints.get_opt(repo).await.expect("get").is_none(),
        "operator must not duplicate a user-authored Maintenance"
    );

    // Disabling does not remove the user's Maintenance, nor change coverage.
    let patch = serde_json::json!({ "spec": { "maintenance": { "enabled": false } } });
    repos
        .patch(repo, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .expect("patch spec.maintenance.enabled=false");
    tokio::time::sleep(Duration::from_secs(15)).await;
    assert!(
        maints.get_opt(foreign).await.expect("get").is_some(),
        "disabling spec.maintenance must never remove a user-authored Maintenance"
    );
    wait_condition(&repos, repo, "MaintenanceConfigured", "True")
        .await
        .expect("external-covered repo stays True even when spec.maintenance is disabled");
}

/// The cluster-scoped path: a `ClusterRepository` with no `spec.maintenance`
/// default-manages a `Maintenance` placed in the operator's own namespace
/// (`KOPIUR_NAMESPACE`, which the e2e harness installs as the e2e namespace),
/// owned by the (cluster-scoped) ClusterRepository.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn cluster_repository_default_creates_managed_maintenance() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let maints: Api<Maintenance> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let crepo = "e2e-defmaint-crepo";
    let _ = crepos
        .create(&PostParams::default(), &cr(cluster_repository_json(crepo)))
        .await;
    wait_phase(&crepos, crepo, "Ready")
        .await
        .expect("ClusterRepository should reach Ready");

    let m = wait_managed_maintenance(&maints, crepo, "ClusterRepository")
        .await
        .expect(
            "operator should create an owned Maintenance for the cluster repo in its namespace",
        );
    let mv = serde_json::to_value(&m).unwrap_or_default();
    assert_eq!(
        mv.pointer("/spec/repository/kind").and_then(|v| v.as_str()),
        Some("ClusterRepository")
    );
    wait_condition(&crepos, crepo, "MaintenanceConfigured", "True")
        .await
        .expect("cluster repo with default-managed maintenance should be True");

    let _ = crepos.delete(crepo, &DeleteParams::default()).await;
}

/// The `kopiur_repository_maintenance_configured` gauge reflects live state via
/// `/metrics`: `1` once the operator manages a `Maintenance` for the repo
/// (default-on), `0` after opting out. Proves the metric surface end-to-end.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn maintenance_configured_reflected_in_metrics() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let repo = "e2e-mxmaint-repo";
    let _ = repos
        .create(&PostParams::default(), &cr(repository_json(repo)))
        .await;
    wait_phase(&repos, repo, "Ready")
        .await
        .expect("Repository should reach Ready");

    // Default-on: gauge reads 1 once the managed Maintenance exists.
    wait_until(
        "maintenance_configured gauge == 1",
        default_timeout(),
        poll_interval(),
        || {
            let client = client.clone();
            async move {
                Ok(scrape_controller_metrics(&client)
                    .await
                    .ok()
                    .filter(|t| maintenance_gauge_is(t, repo, "1"))
                    .map(|_| ()))
            }
        },
    )
    .await
    .expect("gauge should read 1 for a default-managed repo");

    // Opt out → gauge flips to 0.
    let patch = serde_json::json!({ "spec": { "maintenance": { "enabled": false } } });
    repos
        .patch(repo, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .expect("patch spec.maintenance.enabled=false");
    wait_until(
        "maintenance_configured gauge == 0",
        default_timeout(),
        poll_interval(),
        || {
            let client = client.clone();
            async move {
                Ok(scrape_controller_metrics(&client)
                    .await
                    .ok()
                    .filter(|t| maintenance_gauge_is(t, repo, "0"))
                    .map(|_| ()))
            }
        },
    )
    .await
    .expect("gauge should read 0 after opting out");
}

/// True if the exposition has a `kopiur_repository_maintenance_configured` series
/// for `name` whose value equals `want` ("0"/"1").
fn maintenance_gauge_is(text: &str, name: &str, want: &str) -> bool {
    text.lines().any(|l| {
        l.starts_with("kopiur_repository_maintenance_configured{")
            && l.contains(&format!("name=\"{name}\""))
            && l.trim_end().ends_with(&format!(" {want}"))
    })
}

/// Wait until a `Maintenance` named `name` exists and is owned (controller
/// `ownerReference`) by `owner_kind`/`name` — i.e. the operator-managed one.
async fn wait_managed_maintenance(
    maints: &Api<Maintenance>,
    name: &str,
    owner_kind: &str,
) -> anyhow::Result<Maintenance> {
    wait_until(
        &format!("managed Maintenance {name} owned by {owner_kind}"),
        default_timeout(),
        poll_interval(),
        || async {
            match maints.get_opt(name).await? {
                Some(m) => {
                    let owned = m.owner_references().iter().any(|o| {
                        o.kind == owner_kind && o.name == name && o.controller == Some(true)
                    });
                    Ok(owned.then_some(m))
                }
                None => Ok(None),
            }
        },
    )
    .await
}
