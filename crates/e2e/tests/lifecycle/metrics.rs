//! Operator metrics reflect the backup lifecycle.

use super::*;

/// Drive a Snapshot to Succeeded, then assert the controller exposes the expected
/// metric families with sane values — and that the exposition is valid
/// Prometheus text (a regression guard for the OTel→Prometheus name rewrite).
/// The webhook is disabled in the e2e harness, so webhook metrics are covered by
/// the unit tier, not here.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn metrics_reflect_backup_lifecycle() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // A successful backup so phase/size/duration gauges have real values.
    let _ = repos
        .create(&PostParams::default(), &cr(repository_json("e2e-mx-repo")))
        .await;
    wait_phase(&repos, "e2e-mx-repo", "Ready")
        .await
        .expect("Repository should reach Ready");
    configs
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                "e2e-mx-cfg",
                "Repository",
                "e2e-mx-repo",
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create SnapshotPolicy");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                E2E_NAMESPACE,
                "e2e-mx-backup",
                "e2e-mx-cfg",
                retain(),
            )),
        )
        .await
        .expect("create Snapshot");
    wait_phase(&backups, "e2e-mx-backup", "Succeeded")
        .await
        .expect("Snapshot should reach Succeeded");

    // True once the per-resource phase gauge `kopiur_resource_phase{…} == 1` is
    // present. The gauge is recorded by the controller's follow-up reconcile
    // AFTER the mover stamps the terminal phase, so the poll must gate on this
    // EXACT series — gating only on the `kopiur_resource_phase` family returns as
    // soon as any phase series exists (e.g. an earlier Running=1), then races the
    // Succeeded-recording reconcile. Regression: the controller debounce widened
    // that gap until the family-only poll lost the race every run.
    fn phase_gauge_is_one(text: &str, kind: &str, name: &str, phase: &str) -> bool {
        text.lines().any(|l| {
            l.starts_with("kopiur_resource_phase{")
                && l.contains(&format!("kind=\"{kind}\""))
                && l.contains(&format!("name=\"{name}\""))
                && l.contains(&format!("phase=\"{phase}\""))
                && l.trim_end().ends_with(" 1")
        })
    }

    // The Prometheus exporter publishes a family only after first observation and
    // the controller's own self-reconcile must record the Succeeded phase, so
    // poll until the key families AND the specific Succeeded gauge are present.
    let text = wait_until(
        "controller /metrics exposes kopiur families with Snapshot Succeeded==1",
        default_timeout(),
        poll_interval(),
        || {
            let client = client.clone();
            async move {
                match scrape_controller_metrics(&client).await {
                    Ok(t)
                        if t.contains("kopiur_controller_reconciliations_total")
                            && t.contains("kopiur_snapshot_size_bytes")
                            && phase_gauge_is_one(&t, "Snapshot", "e2e-mx-backup", "Succeeded") =>
                    {
                        Ok(Some(t))
                    }
                    // Not ready yet, or the proxy isn't up — keep polling.
                    _ => Ok(None),
                }
            }
        },
    )
    .await
    .expect("controller should expose the kopiur metric families with Snapshot Succeeded==1");

    // Reconcile loop metrics, per kind.
    assert!(
        text.contains("kopiur_controller_reconciliations_total{")
            && text.contains("kind=\"Snapshot\""),
        "missing per-kind reconciliations counter:\n{text}"
    );
    // Histogram buckets present (validates the OTel histogram → _bucket rewrite).
    assert!(
        text.contains("kopiur_controller_reconcile_duration_seconds_bucket"),
        "missing reconcile duration histogram buckets"
    );
    // Our backup's phase gauge: Succeeded == 1 (guaranteed present — the poll
    // above gates on exactly this series).
    assert!(
        phase_gauge_is_one(&text, "Snapshot", "e2e-mx-backup", "Succeeded"),
        "expected kopiur_resource_phase ...Snapshot...Succeeded == 1:\n{text}"
    );
    // Snapshot stats gauges populated with a positive size.
    let positive_size = text.lines().any(|l| {
        l.starts_with("kopiur_snapshot_size_bytes{")
            && l.contains("name=\"e2e-mx-backup\"")
            && l.rsplit(' ')
                .next()
                .and_then(|v| v.parse::<f64>().ok())
                .is_some_and(|v| v > 0.0)
    });
    assert!(
        positive_size,
        "expected positive kopiur_snapshot_size_bytes:\n{text}"
    );
    // Process RSS gauge present and positive — guards the new
    // `kopiur_process_resident_memory_bytes` observable (and its /proc/self/statm
    // read) so the controller's footprint stays measurable. The callback observes on
    // every collect, so the same scrape that carries the series above carries this.
    let rss_positive = text.lines().any(|l| {
        l.starts_with("kopiur_process_resident_memory_bytes")
            && l.rsplit(' ')
                .next()
                .and_then(|v| v.parse::<f64>().ok())
                .is_some_and(|v| v > 0.0)
    });
    assert!(
        rss_positive,
        "expected positive kopiur_process_resident_memory_bytes:\n{text}"
    );
    // Valid Prometheus exposition: HELP/TYPE metadata present.
    assert!(
        text.contains("# TYPE kopiur_controller_reconciliations_total counter"),
        "exposition should carry # TYPE metadata"
    );

    // ---- store-backed metrics semantics (issues #172/#175) ----------------

    let policy_name = "e2e-mx-cfg";

    // The Succeeded Snapshot's phase line AND its size-bytes line carry the
    // `policy` label sourced from spec.policyRef.
    let phase_line = text
        .lines()
        .find(|l| {
            l.starts_with("kopiur_resource_phase{")
                && l.contains("name=\"e2e-mx-backup\"")
                && l.contains("phase=\"Succeeded\"")
        })
        .unwrap_or_else(|| panic!("missing Succeeded phase line for e2e-mx-backup:\n{text}"));
    assert!(
        phase_line.contains(&format!("policy=\"{policy_name}\"")),
        "expected policy label on the phase line:\n{phase_line}"
    );
    let size_line = text
        .lines()
        .find(|l| {
            l.starts_with("kopiur_snapshot_size_bytes{") && l.contains("name=\"e2e-mx-backup\"")
        })
        .unwrap_or_else(|| panic!("missing kopiur_snapshot_size_bytes for e2e-mx-backup:\n{text}"));
    assert!(
        size_line.contains(&format!("policy=\"{policy_name}\"")),
        "expected policy label on the size_bytes line:\n{size_line}"
    );

    // Active-only emission: never a 0-valued kopiur_resource_phase series (the
    // old enumerate-and-reset behavior flooded /metrics with phase="…"}=0 lines
    // for every inactive phase).
    assert!(
        !text
            .lines()
            .any(|l| l.starts_with("kopiur_resource_phase") && l.trim_end().ends_with(" 0")),
        "kopiur_resource_phase must never emit a 0-valued series:\n{text}"
    );

    // Per-policy "latest successful backup" family: populated for the policy
    // this scenario drove. `status.timing.durationSeconds` is integer seconds
    // and the e2e backup can complete in under a second, so 0 is a legitimate
    // duration — that series only asserts presence + a parseable, non-negative
    // value. Size and the success timestamp are always strictly positive.
    for (metric, min_inclusive) in [
        ("kopiur_policy_last_backup_duration_seconds", 0.0),
        ("kopiur_policy_last_backup_size_bytes", f64::MIN_POSITIVE),
        (
            "kopiur_policy_last_backup_success_timestamp_seconds",
            f64::MIN_POSITIVE,
        ),
    ] {
        let line = text
            .lines()
            .find(|l| {
                l.starts_with(&format!("{metric}{{"))
                    && l.contains(&format!("policy=\"{policy_name}\""))
            })
            .unwrap_or_else(|| panic!("missing {metric} for policy {policy_name}:\n{text}"));
        let value: f64 = line
            .rsplit(' ')
            .next()
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or_else(|| panic!("unparseable value for {metric}:\n{line}"));
        assert!(
            value >= min_inclusive,
            "expected {metric} >= {min_inclusive}, got {value}:\n{line}"
        );
    }

    // Completion counter: a terminal (Succeeded) transition recorded once, with
    // the result and policy labels, and — unlike the observable phase gauge —
    // durable across the CR's eventual deletion (issue #175).
    let completed_line = text
        .lines()
        .find(|l| {
            l.starts_with("kopiur_snapshots_completed_total{")
                && l.contains("result=\"succeeded\"")
                && l.contains(&format!("policy=\"{policy_name}\""))
        })
        .unwrap_or_else(|| {
            panic!("missing kopiur_snapshots_completed_total{{result=\"succeeded\"}} for policy {policy_name}:\n{text}")
        });
    let completed_value: f64 = completed_line
        .rsplit(' ')
        .next()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or_else(|| panic!("unparseable completed value:\n{completed_line}"));
    assert!(
        completed_value >= 1.0,
        "expected kopiur_snapshots_completed_total >= 1:\n{completed_line}"
    );

    // THE regression pin (issues #172/#175): once the Snapshot CR is deleted (and
    // its finalizer has run), every one of its per-resource series must be absent
    // from the NEXT scrape. Before the store-backed conversion these were sync
    // gauges that could only be overwritten, never dropped, so a deleted CR's
    // series lingered forever — this assertion would time out on that code.
    backups
        .delete("e2e-mx-backup", &DeleteParams::default())
        .await
        .expect("delete Snapshot");
    wait_until(
        "e2e-mx-backup removed after finalizer",
        default_timeout(),
        poll_interval(),
        || async {
            match backups.get_opt("e2e-mx-backup").await? {
                Some(_) => Ok(None),
                None => Ok(Some(())),
            }
        },
    )
    .await
    .expect("Snapshot CR should be removed once the finalizer runs");

    wait_until(
        "kopiur metrics no longer carry any series for the deleted Snapshot",
        default_timeout(),
        poll_interval(),
        || {
            let client = client.clone();
            async move {
                match scrape_controller_metrics(&client).await {
                    Ok(t) if !t.lines().any(|l| l.contains("name=\"e2e-mx-backup\"")) => {
                        Ok(Some(()))
                    }
                    // Series still present, or the proxy isn't up — keep polling.
                    _ => Ok(None),
                }
            }
        },
    )
    .await
    .expect(
        "all kopiur_resource_phase/kopiur_snapshot_*/kopiur_snapshot_last_success_timestamp_seconds \
         series for the deleted Snapshot must disappear from /metrics (#172/#175)",
    );
}
