//! Ignore rules end to end: the default excludes and removing a rule.

use super::*;

// --- task PR4: default `files.ignoreRules` OS-artifact excludes ---

/// Seed the test's OWN dynamic source PVC (never the shared `e2e-src` — content
/// written there would contaminate other shards' assertions, mirrors
/// `hooks.rs`'s `ensure_hooks_world`) with a `lost+found/` dir (the default
/// exclude the test proves) plus a `keep.txt` control file (proves the backup
/// isn't just empty/failed).
async fn ensure_ignore_rules_source(client: &Client, src_pvc: &str) {
    use kopiur_e2e::apply::{Fixture, apply_all};
    let fixtures: Vec<Fixture> = vec![builders::dynamic_pvc(E2E_NAMESPACE, src_pvc, "1Gi").into()];
    apply_all(client, &fixtures).await.expect("source PVC");

    let seeder = format!("{src_pvc}-seed");
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    if pods.get_opt(&seeder).await.ok().flatten().is_none() {
        let pod = builders::one_shot_pod(
            E2E_NAMESPACE,
            &seeder,
            &[
                "sh",
                "-c",
                "mkdir -p /data/lost+found && echo leftover > /data/lost+found/leftover.txt \
                 && echo keep > /data/keep.txt",
            ],
            &[(src_pvc, "/data")],
        );
        let _ = pods.create(&PostParams::default(), &pod).await;
    }
    wait::pod_succeeded(client, E2E_NAMESPACE, &seeder)
        .await
        .expect("ignore-rules source seeder pod should succeed");
}

/// Restore `snapshot` into a fresh PVC and assert, via a reader pod, that
/// `keep.txt` (the control file) IS present and `lost+found` (the default
/// exclude) is ABSENT — proving the default `files.ignoreRules` set actually
/// excludes at the kopia layer, end to end.
async fn assert_lost_and_found_excluded(client: &Client, snapshot: &str) {
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = format!("{snapshot}-verify");
    let dst = format!("{snapshot}-dst");
    let restore = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": REPO },
            "source": { "snapshotRef": { "name": snapshot } },
            "target": { "pvc": { "name": dst, "capacity": "1Gi" } }
        }
    });
    let _ = restores.create(&PostParams::default(), &cr(restore)).await;
    wait_phase(&restores, &name, "Completed")
        .await
        .expect("verification restore should complete");

    let reader = format!("{snapshot}-reader");
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    if pods.get_opt(&reader).await.ok().flatten().is_none() {
        let script = "test -f /restore/keep.txt && test ! -e /restore/lost+found";
        let pod = builders::one_shot_pod(
            E2E_NAMESPACE,
            &reader,
            &["sh", "-c", script],
            &[(dst.as_str(), "/restore")],
        );
        let _ = pods.create(&PostParams::default(), &pod).await;
    }
    wait::pod_succeeded(client, E2E_NAMESPACE, &reader)
        .await
        .unwrap_or_else(|e| {
            panic!(
                "keep.txt must survive the default backup AND lost+found must be excluded by \
                 the default ignoreRules set: {e}"
            )
        });
    let _ = restores.delete(&name, &DeleteParams::default()).await;
    let _ = pods.delete(&reader, &DeleteParams::default()).await;
}

/// The load-bearing end-to-end proof for task PR4: a `SnapshotPolicy` with NO
/// `files` block at all (the common case — most policies never set it) must
/// still exclude the default OS-artifact set at the kopia layer. A negative
/// control proves the fixture is real: WITHOUT the default (explicit
/// `ignoreRules: []`, full opt-out) the same `lost+found` dir survives the
/// round trip, so the positive case passing means the default actually did the
/// excluding, not that the fixture never had anything to exclude.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn default_ignore_rules_exclude_lost_and_found_end_to_end() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    ensure_knobs_repo(&client).await;

    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // Positive case: absent `files:` — the default set must exclude lost+found.
    let src_default = "e2e-ignorerules-src-default";
    ensure_ignore_rules_source(&client, src_default).await;
    let cfg_default = snapshot_policy_json(
        E2E_NAMESPACE,
        "e2e-ignorerules-default-cfg",
        "Repository",
        REPO,
        serde_json::json!({ "sources": [ { "pvc": { "name": src_default } } ] }),
    );
    let _ = configs
        .create(&PostParams::default(), &cr(cfg_default))
        .await;
    let _ = backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                "e2e-ignorerules-default",
                "e2e-ignorerules-default-cfg",
                serde_json::json!({}),
            )),
        )
        .await;
    wait_phase(&backups, "e2e-ignorerules-default", "Succeeded")
        .await
        .expect("default backup (no files: block) should succeed");
    assert_lost_and_found_excluded(&client, "e2e-ignorerules-default").await;

    // Negative control: explicit `ignoreRules: []` (full opt-out) — the same
    // source's lost+found dir must NOT be excluded, proving the positive case
    // above genuinely exercised the default rather than an inert fixture.
    let src_optout = "e2e-ignorerules-src-optout";
    ensure_ignore_rules_source(&client, src_optout).await;
    let cfg_optout = snapshot_policy_json(
        E2E_NAMESPACE,
        "e2e-ignorerules-optout-cfg",
        "Repository",
        REPO,
        serde_json::json!({
            "sources": [ { "pvc": { "name": src_optout } } ],
            "files": { "ignoreRules": [] }
        }),
    );
    let _ = configs
        .create(&PostParams::default(), &cr(cfg_optout))
        .await;
    let _ = backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                "e2e-ignorerules-optout",
                "e2e-ignorerules-optout-cfg",
                serde_json::json!({}),
            )),
        )
        .await;
    wait_phase(&backups, "e2e-ignorerules-optout", "Succeeded")
        .await
        .expect("opt-out backup (ignoreRules: []) should succeed");

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = "e2e-ignorerules-optout-verify";
    let dst = "e2e-ignorerules-optout-dst";
    let restore = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": REPO },
            "source": { "snapshotRef": { "name": "e2e-ignorerules-optout" } },
            "target": { "pvc": { "name": dst, "capacity": "1Gi" } }
        }
    });
    let _ = restores.create(&PostParams::default(), &cr(restore)).await;
    wait_phase(&restores, name, "Completed")
        .await
        .expect("opt-out verification restore should complete");
    let reader = "e2e-ignorerules-optout-reader";
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    if pods.get_opt(reader).await.ok().flatten().is_none() {
        let pod = builders::one_shot_pod(
            E2E_NAMESPACE,
            reader,
            &["sh", "-c", "test -e /restore/lost+found"],
            &[(dst, "/restore")],
        );
        let _ = pods.create(&PostParams::default(), &pod).await;
    }
    wait::pod_succeeded(&client, E2E_NAMESPACE, reader)
        .await
        .expect(
            "with ignoreRules: [] (opt-out), lost+found must SURVIVE the round trip — if this \
             failed, the fixture no longer proves the positive case above meant anything",
        );
}

// --- #681: a rule removed from `files.ignoreRules` must stop applying ---

/// Restore `snapshot` into a fresh PVC and run `script` (a `sh -c` test against
/// `/restore`) in a reader pod; panic with `why` unless it exits 0.
async fn assert_restored_tree(client: &Client, snapshot: &str, script: &str, why: &str) {
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = format!("{snapshot}-verify");
    let dst = format!("{snapshot}-dst");
    let restore = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": REPO },
            "source": { "snapshotRef": { "name": snapshot } },
            "target": { "pvc": { "name": dst, "capacity": "1Gi" } }
        }
    });
    let _ = restores.create(&PostParams::default(), &cr(restore)).await;
    wait_phase(&restores, &name, "Completed")
        .await
        .unwrap_or_else(|e| panic!("restore of {snapshot} should complete: {e}"));

    let reader = format!("{snapshot}-reader");
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    if pods.get_opt(&reader).await.ok().flatten().is_none() {
        let pod = builders::one_shot_pod(
            E2E_NAMESPACE,
            &reader,
            &["sh", "-c", script],
            &[(dst.as_str(), "/restore")],
        );
        let _ = pods.create(&PostParams::default(), &pod).await;
    }
    wait::pod_succeeded(client, E2E_NAMESPACE, &reader)
        .await
        .unwrap_or_else(|e| panic!("{snapshot}: {why} (`{script}`): {e}"));
    let _ = restores.delete(&name, &DeleteParams::default()).await;
    let _ = pods.delete(&reader, &DeleteParams::default()).await;
}

/// #681, end to end: kopia STORES the per-source policy, and the mover used to
/// only `--add-ignore` into it, so a rule removed from the `SnapshotPolicy`
/// kept excluding its path on every later snapshot. One policy, one PVC, three
/// snapshots, each restored and inspected:
///
/// 1. `[/thumbs, /cache]`: both excluded (the control: the rules were stored).
/// 2. `[/cache]`: `thumbs/` must be BACK, and `cache/` still excluded. On the
///    old code `thumbs/` stays missing; a naive `--clear-ignore --add-ignore`
///    fix would bring `cache/` back too (kopia drops the adds beside a clear).
/// 3. `[]`: `cache/` must be back. The old mover skipped kopia entirely for a
///    spec this empty, so the stored rule survived.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn removing_an_ignore_rule_stops_excluding_it_end_to_end() {
    use kube::api::{Patch, PatchParams};

    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    ensure_knobs_repo(&client).await;

    let src = "e2e-ignorechange-src";
    {
        use kopiur_e2e::apply::{Fixture, apply_all};
        let fixtures: Vec<Fixture> = vec![builders::dynamic_pvc(E2E_NAMESPACE, src, "1Gi").into()];
        apply_all(&client, &fixtures).await.expect("source PVC");
        let seeder = format!("{src}-seed");
        let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
        if pods.get_opt(&seeder).await.ok().flatten().is_none() {
            let pod = builders::one_shot_pod(
                E2E_NAMESPACE,
                &seeder,
                &[
                    "sh",
                    "-c",
                    "mkdir -p /data/thumbs /data/cache && echo t > /data/thumbs/t.txt \
                     && echo c > /data/cache/c.txt && echo keep > /data/keep.txt",
                ],
                &[(src, "/data")],
            );
            let _ = pods.create(&PostParams::default(), &pod).await;
        }
        wait::pod_succeeded(&client, E2E_NAMESPACE, &seeder)
            .await
            .expect("ignore-change source seeder pod should succeed");
    }

    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let cfg = "e2e-ignorechange-cfg";
    let _ = configs
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                cfg,
                "Repository",
                REPO,
                serde_json::json!({
                    "sources": [ { "pvc": { "name": src } } ],
                    "files": { "ignoreRules": ["/thumbs", "/cache"] }
                }),
            )),
        )
        .await;

    let steps: [(&[&str], &str, &str, &str); 3] = [
        (
            &["/thumbs", "/cache"],
            "e2e-ignorechange-1",
            "test -f /restore/keep.txt && test ! -e /restore/thumbs && test ! -e /restore/cache",
            "both rules must exclude their dirs (control: the fixture and rules are real)",
        ),
        (
            &["/cache"],
            "e2e-ignorechange-2",
            "test -f /restore/keep.txt && test -f /restore/thumbs/t.txt && test ! -e /restore/cache",
            "/thumbs was removed from ignoreRules so thumbs/ must be backed up again (#681), \
             while the kept /cache rule must still exclude cache/",
        ),
        (
            &[],
            "e2e-ignorechange-3",
            "test -f /restore/keep.txt && test -f /restore/thumbs/t.txt && test -f /restore/cache/c.txt",
            "with ignoreRules: [] nothing may be excluded, including a rule an earlier run stored",
        ),
    ];
    for (rules, snapshot, script, why) in steps {
        configs
            .patch(
                cfg,
                &PatchParams::default(),
                &Patch::Merge(serde_json::json!({ "spec": { "files": { "ignoreRules": rules } } })),
            )
            .await
            .unwrap_or_else(|e| panic!("patch ignoreRules to {rules:?}: {e}"));
        let _ = backups
            .create(
                &PostParams::default(),
                &cr(snapshot_json(
                    E2E_NAMESPACE,
                    snapshot,
                    cfg,
                    serde_json::json!({}),
                )),
            )
            .await;
        wait_phase(&backups, snapshot, "Succeeded")
            .await
            .unwrap_or_else(|e| panic!("{snapshot} (ignoreRules {rules:?}) should succeed: {e}"));
        assert_restored_tree(&client, snapshot, script, why).await;
    }
}
