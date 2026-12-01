//! Maintenance ownership between clusters sharing a repository.

use super::*;

/// A `Maintenance`'s (or any CR's) `status.conditions[type=type_].(status,reason)`.
fn condition(status: &serde_json::Value, type_: &str) -> Option<(String, String)> {
    status
        .get("conditions")
        .and_then(|c| c.as_array())
        .and_then(|a| {
            a.iter()
                .find(|c| c.get("type").and_then(|t| t.as_str()) == Some(type_))
        })
        .map(|c| {
            (
                c.get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                c.get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
            )
        })
}

/// Request a manual maintenance run via the run-requested/run-mode annotations
/// on the (operator-managed) `Maintenance` CR and wait until `status.manualRun`
/// pins THIS request with a terminal phase (`Succeeded` — the mover Job exits 0
/// whether it actually ran maintenance or yielded the lease; see
/// `crates/mover/src/main.rs`'s `LeaseAction::Yield` arm). Mirrors
/// `credential_projection.rs`'s `run_manual_maintenance`.
async fn run_manual_maintenance(maints: &Api<Maintenance>, name: &str) {
    let requested = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    let patch = serde_json::json!({ "metadata": { "annotations": {
        kopiur_api::consts::RUN_REQUESTED_ANNOTATION: requested,
        kopiur_api::consts::RUN_MODE_ANNOTATION: "quick",
    }}});
    maints
        .patch(name, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .expect("annotate Maintenance with a manual run request");
    wait_until(
        &format!("{name} manualRun {requested} terminal"),
        default_timeout(),
        poll_interval(),
        || async {
            let status = status_json(maints, name).await;
            let m = status.get("manualRun");
            let matches_request = m
                .and_then(|m| m.get("requestedAt"))
                .and_then(|v| v.as_str())
                == Some(requested.as_str());
            let phase = m.and_then(|m| m.get("phase")).and_then(|v| v.as_str());
            Ok((matches_request && phase == Some("Succeeded")).then_some(()))
        },
    )
    .await
    .unwrap_or_else(|e| panic!("manual maintenance run {requested} must succeed: {e}"));
}

/// (d1) A repository already claimed by a PEER cluster's cluster-qualified
/// maintenance lease: this cluster's managed `Maintenance` must YIELD
/// (`LeaseOwned=False` / `LeaseHeldByOther`), never run, and — the
/// anti-restamp / anti-ping-pong assertion — a forced bootstrap re-run (a spec
/// nudge) must NOT restamp the owner to itself: `RestampPolicy::OwnFormatsOnly`
/// only re-stamps an empty or ALIAS-recognized owner, never an unrecognized
/// foreign one (pre-M6 code used `AnyStale` here and would have clobbered it,
/// causing an infinite cross-cluster ping-pong on a shared repo).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn maintenance_yields_to_peer_cluster_owner() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Minio]).await.expect("provision MinIO");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let maints: Api<Maintenance> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let name = "e2e-mc-d1";
    let bucket = "kopiur-mc-d1";
    // The peer cluster's ("west") qualified lease identity for a ClusterRepository
    // named `name`: `kopiur/west/clusterrepository/<name>` dot-joined by
    // `kopia_lease_identity` to `kopiur.west.clusterrepository.<name>`.
    let peer_hostname = format!("kopiur.west.clusterrepository.{name}");
    let peer_owner = format!("kopiur@{peer_hostname}");

    // Seed the repository AND stamp the peer's maintenance ownership, entirely
    // out-of-band (raw kopia, never kopiur).
    run_seeder(
        &client,
        "e2e-mc-d1-seed",
        &[
            SeedStep::WipeBucket { bucket },
            SeedStep::WriteFile {
                dir: "seed",
                file: "f.txt",
                content: "peer-owned-repo",
            },
            SeedStep::CreateRepo {
                bucket,
                username: "seed",
                hostname: "seed-init",
            },
            SeedStep::Snapshot { dir: "seed" },
            SeedStep::ConnectRepo {
                bucket,
                username: "kopiur",
                hostname: &peer_hostname,
            },
            SeedStep::ClaimMaintenance,
        ],
    )
    .await;

    // Adopt (create: false) — the repository and its peer-claimed lease
    // already exist; this cluster ("east") must never clobber either.
    crepos
        .create(
            &PostParams::default(),
            &cr(crepo_json(
                name,
                bucket,
                "east",
                serde_json::json!({ "all": true }),
                false,
                true,
                None,
            )),
        )
        .await
        .expect("create adopting ClusterRepository");
    wait_phase(&crepos, name, "Ready")
        .await
        .expect("adopting ClusterRepository should reach Ready");

    wait_until(
        "the operator-managed Maintenance CR appears",
        default_timeout(),
        poll_interval(),
        || async { maints.get_opt(name).await },
    )
    .await
    .expect("the operator should manage a Maintenance CR for this repository");

    run_manual_maintenance(&maints, name).await;
    let s = status_json(&maints, name).await;
    assert_eq!(
        condition(&s, "LeaseOwned"),
        Some(("False".to_string(), "LeaseHeldByOther".to_string())),
        "the run must yield to the peer's lease: {s}"
    );
    // `status.full.lastHandledAt` DOES get stamped almost immediately (the
    // first-ever cron slot for a freshly-adopted Maintenance is already "due" —
    // `mode_after` falls back to a year ago — so the controller's own schedule
    // picks it up and records it "handled" whether the Job ran or yielded); the
    // load-bearing assertion is `lastRunAt`, which ONLY the mover's
    // `maintenance_ran_body` sets on an ACTUAL claimed run (never on a yield).
    assert!(
        s.pointer("/full/lastRunAt").is_none(),
        "a yielded run must never have run full maintenance: {s}"
    );
    assert_eq!(
        s.pointer("/ownership/owner").and_then(|v| v.as_str()),
        Some(peer_owner.as_str()),
        "the observed holder must be the peer's owner, verbatim: {s}"
    );

    // Force a bootstrap re-run (a spec nudge) and prove it does NOT restamp:
    // wait for a FRESH bootstrap to actually complete (catalog.lastRefreshAt
    // advances), then re-check the lease — it must STILL yield, to the SAME
    // peer owner, unchanged.
    let before = status_json(&crepos, name)
        .await
        .pointer("/catalog/lastRefreshAt")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    bump_catalog(&crepos, name, 3650).await;
    wait_until(
        "a fresh bootstrap ran after the spec nudge",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&crepos, name).await;
            let refreshed = s
                .pointer("/catalog/lastRefreshAt")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            Ok((refreshed.is_some() && refreshed != before).then_some(()))
        },
    )
    .await
    .expect("the spec nudge should recycle the bootstrap Job for a fresh connect");

    run_manual_maintenance(&maints, name).await;
    let s = status_json(&maints, name).await;
    assert_eq!(
        condition(&s, "LeaseOwned"),
        Some(("False".to_string(), "LeaseHeldByOther".to_string())),
        "the run must STILL yield after the bootstrap re-run (no restamp): {s}"
    );
    assert_eq!(
        s.pointer("/ownership/owner").and_then(|v| v.as_str()),
        Some(peer_owner.as_str()),
        "the bootstrap re-run must NEVER have restamped the peer's owner: {s}"
    );
    assert!(
        s.pointer("/full/lastRunAt").is_none(),
        "still no full maintenance run: {s}"
    );

    let _ = crepos.delete(name, &DeleteParams::default()).await;
}

/// (d2) A repository stamped with the LEGACY (pre-M6, pre-cluster-identity)
/// maintenance-owner format upgrades on first claim: the managed
/// `Maintenance`'s `ownership.owner`/`ownerAliases` are the NEW cluster-qualified
/// lease + the recognized legacy alias, the bootstrap's connect-to-existing
/// self-heal restamps kopia's recorded owner to the new format (recognized via
/// the alias), and the very next run claims the lease cleanly.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn legacy_owner_upgrades_on_first_claim() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Minio]).await.expect("provision MinIO");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let maints: Api<Maintenance> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let name = "e2e-mc-d2";
    let bucket = "kopiur-mc-d2";
    // The LEGACY (pre-M6) lease format for a ClusterRepository named `name`:
    // `kopiur/clusterrepository/<name>` sanitized whole-string to
    // `kopiur-clusterrepository-<name>`.
    let legacy_hostname = format!("kopiur-clusterrepository-{name}");

    run_seeder(
        &client,
        "e2e-mc-d2-seed",
        &[
            SeedStep::WipeBucket { bucket },
            SeedStep::WriteFile {
                dir: "seed",
                file: "f.txt",
                content: "legacy-owned-repo",
            },
            SeedStep::CreateRepo {
                bucket,
                username: "seed",
                hostname: "seed-init",
            },
            SeedStep::Snapshot { dir: "seed" },
            SeedStep::ConnectRepo {
                bucket,
                username: "kopiur",
                hostname: &legacy_hostname,
            },
            SeedStep::ClaimMaintenance,
        ],
    )
    .await;

    crepos
        .create(
            &PostParams::default(),
            &cr(crepo_json(
                name,
                bucket,
                "east",
                serde_json::json!({ "all": true }),
                false,
                true,
                None,
            )),
        )
        .await
        .expect("create adopting ClusterRepository");
    wait_phase(&crepos, name, "Ready")
        .await
        .expect("adopting ClusterRepository should reach Ready");

    let maint = wait_until(
        "the operator-managed Maintenance CR appears",
        default_timeout(),
        poll_interval(),
        || async { maints.get_opt(name).await },
    )
    .await
    .expect("the operator should manage a Maintenance CR for this repository");

    let v = serde_json::to_value(&maint).unwrap();
    assert_eq!(
        v.pointer("/spec/ownership/owner").and_then(|x| x.as_str()),
        Some(format!("kopiur/east/clusterrepository/{name}").as_str()),
        "the managed lease must be cluster-qualified: {v}"
    );
    assert_eq!(
        v.pointer("/spec/ownership/ownerAliases"),
        Some(&serde_json::json!([format!(
            "kopiur/clusterrepository/{name}"
        )])),
        "the PRE-cluster lease must be recorded as the migration alias: {v}"
    );

    run_manual_maintenance(&maints, name).await;
    let s = status_json(&maints, name).await;
    assert_eq!(
        condition(&s, "LeaseOwned"),
        Some(("True".to_string(), "LeaseClaimed".to_string())),
        "the alias-recognized legacy owner should be upgraded and claimed cleanly: {s}"
    );

    let _ = crepos.delete(name, &DeleteParams::default()).await;
}
