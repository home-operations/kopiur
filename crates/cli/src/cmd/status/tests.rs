use super::*;
use chrono::TimeZone;
use kopiur_api::SnapshotReplicationRunStats;
use kopiur_ops::status::{
    InFlight, PolicyRow, RepoRow, ScheduleRow, SnapshotReplicationRow, StalledRow,
};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap()
}

fn sample() -> StatusReport {
    StatusReport {
        repositories: vec![
            RepoRow {
                kind: "Repository".to_string(),
                name: "nas".into(),
                namespace: Some("media".into()),
                phase: "Ready".into(),
                backend: "S3".into(),
                mode: "ReadWrite".into(),
                suspended: false,
                maintenance: "configured".into(),
                cluster: None,
                foreign_snapshots: None,
                discovered: None,
                coverage: None,
                problem: None,
            },
            RepoRow {
                kind: "ClusterRepository".to_string(),
                name: "offsite".into(),
                namespace: None,
                phase: "Failed".into(),
                backend: "B2".into(),
                mode: "ReadWrite".into(),
                suspended: false,
                maintenance: "-".into(),
                cluster: Some("east".into()),
                foreign_snapshots: Some(3),
                discovered: Some(17),
                coverage: None,
                problem: Some("credentials rejected; fix the Secret".into()),
            },
        ],
        policies: vec![PolicyRow {
            name: "nightly".into(),
            namespace: "media".into(),
            repository: "Repository/nas".into(),
            suspended: false,
            last_snapshot: Some("2026-06-11T03:00:12Z".into()),
            last_verified: None,
        }],
        schedules: vec![ScheduleRow {
            name: "nightly".into(),
            namespace: "media".into(),
            policy: "nightly".into(),
            cron: "0 3 * * *".into(),
            suspended: false,
            last_fire: Some("2026-06-11T03:00:00Z".into()),
            next_fire: Some("2026-06-12T03:00:00Z".into()),
            consecutive_failures: Some(2),
        }],
        snapshot_replications: vec![SnapshotReplicationRow {
            name: "to-offsite".into(),
            namespace: "media".into(),
            source: "Repository/nas".into(),
            destination: "ClusterRepository/offsite".into(),
            phase: "Succeeded".into(),
            suspended: false,
            last_replicated: Some("2026-06-11T06:00:00Z".into()),
            last_run: Some(SnapshotReplicationRunStats {
                identities_selected: Some(4),
                snapshots_copied: Some(12),
                already_present: Some(88),
                failed: Some(0),
                pruned: Some(2),
                incomplete_skipped: None,
            }),
            problem: Some("destination repository not Ready".into()),
        }],
        in_flight: InFlight {
            snapshots: 1,
            restores: 0,
        },
        stalled: vec![StalledRow {
            kind: "Snapshot".to_string(),
            object: "media/oops".into(),
            message: "terminal kopia failure".into(),
            since: None,
        }],
    }
}

#[test]
fn discovered_cell_appends_non_complete_coverage() {
    // Never scanned: the empty cell, regardless of coverage.
    assert_eq!(discovered_cell(None, None), EMPTY_CELL);
    // No coverage recorded (pre-#476 operator) or Complete: count only.
    assert_eq!(discovered_cell(Some(7836), None), "7836");
    assert_eq!(
        discovered_cell(Some(7836), Some(&CatalogCoverage::Complete)),
        "7836"
    );
    // A capped / partial scan says so after the count.
    assert_eq!(
        discovered_cell(Some(7836), Some(&CatalogCoverage::Partial)),
        "7836 (partial)"
    );
    assert_eq!(
        discovered_cell(Some(1000), Some(&CatalogCoverage::Capped)),
        "1000 (capped)"
    );
    // A value from a newer operator surfaces lowercased, never hidden.
    assert_eq!(
        discovered_cell(Some(5), Some(&CatalogCoverage::Unknown("Sampled".into()))),
        "5 (sampled)"
    );
}

#[test]
fn render_shows_partial_coverage_in_the_discovered_column() {
    let mut report = sample();
    report.repositories[1].coverage = Some(CatalogCoverage::Partial);
    let text = render(&report, now());
    assert!(
        text.lines()
            .any(|l| l.starts_with("ClusterRepository") && l.ends_with("17 (partial)")),
        "{text}"
    );
    let v = serde_json::to_value(&report).unwrap();
    assert_eq!(v["repositories"][1]["coverage"], "Partial");
    assert!(v["repositories"][0].get("coverage").is_none());
}

#[test]
fn render_shows_sections_problems_and_stalled() {
    let text = render(&sample(), now());
    assert!(text.contains("REPOSITORIES"), "{text}");
    assert!(text.contains("Repository         nas"), "{text}");
    // Multi-cluster columns: unset shows the empty-cell dash, set shows the
    // cluster name and foreign-snapshot count.
    assert!(text.contains("CLUSTER"), "{text}");
    assert!(text.contains("FOREIGN"), "{text}");
    assert!(
        text.lines()
            .any(|l| l.starts_with("ClusterRepository") && l.contains("east") && l.contains('3')),
        "{text}"
    );
    // A non-Ready repo carries its Ready-condition message inline.
    assert!(
        text.contains("! ClusterRepository/offsite: credentials rejected"),
        "{text}"
    );
    assert!(text.contains("LAST-SNAPSHOT"), "{text}");
    assert!(text.contains("9h ago"), "{text}");
    assert!(
        text.contains("IN FLIGHT: 1 snapshot(s), 0 restore(s)"),
        "{text}"
    );
    assert!(text.contains("STALLED"), "{text}");
    assert!(
        text.contains("! Snapshot media/oops: terminal kopia failure"),
        "{text}"
    );
    // consecutiveFailures surfaces in the FAILURES column.
    assert!(
        text.lines()
            .any(|l| l.contains("0 3 * * *") && l.ends_with('2')),
        "{text}"
    );
}

#[test]
fn the_discovered_column_shows_the_catalog_count_or_the_empty_cell() {
    let text = render(&sample(), now());
    assert!(text.contains("DISCOVERED"), "{text}");
    // A scanned repository shows its count — plain inventory, no judgment.
    assert!(
        text.lines()
            .any(|l| l.starts_with("ClusterRepository") && l.ends_with("17")),
        "{text}"
    );
    // A never-scanned repository shows the empty-cell dash (the row's
    // trailing columns are all unset, and Table strips trailing padding).
    assert!(
        text.lines()
            .any(|l| l.starts_with("Repository ") && l.ends_with(EMPTY_CELL)),
        "{text}"
    );
}

#[test]
fn render_shows_the_snapshot_replication_section_with_last_run_counts() {
    let text = render(&sample(), now());
    assert!(text.contains("SNAPSHOT REPLICATIONS"), "{text}");
    // source→dest, phase, lastReplicated, and the five lastRun counters.
    assert!(
        text.lines().any(|l| l.starts_with("to-offsite")
            && l.contains("Repository/nas")
            && l.contains("ClusterRepository/offsite")
            && l.contains("Succeeded")
            && l.contains("6h ago")),
        "{text}"
    );
    for header in ["SELECTED", "COPIED", "PRESENT", "FAILED", "PRUNED"] {
        assert!(text.contains(header), "missing {header}: {text}");
    }
    assert!(
        text.lines()
            .any(|l| l.starts_with("to-offsite") && l.contains("88")),
        "alreadyPresent count must render: {text}"
    );
    // The Ready-condition problem line renders like the repository ones.
    assert!(
        text.contains("! SnapshotReplication media/to-offsite: destination repository not Ready"),
        "{text}"
    );
}

#[test]
fn empty_snapshot_replications_render_no_section() {
    let mut report = sample();
    report.snapshot_replications.clear();
    let text = render(&report, now());
    assert!(!text.contains("SNAPSHOT REPLICATIONS"), "{text}");
}

#[test]
fn snapshot_replication_row_serializes_last_run_camel_case() {
    let v = serde_json::to_value(sample()).unwrap();
    let row = &v["snapshotReplications"][0];
    assert_eq!(row["lastReplicated"], "2026-06-11T06:00:00Z");
    assert_eq!(row["lastRun"]["identitiesSelected"], 4);
    assert_eq!(row["lastRun"]["snapshotsCopied"], 12);
    assert_eq!(row["lastRun"]["alreadyPresent"], 88);
    assert_eq!(row["lastRun"]["failed"], 0);
    assert_eq!(row["lastRun"]["pruned"], 2);
}

#[test]
fn report_serializes_camel_case_for_machine_output() {
    let v = serde_json::to_value(sample()).unwrap();
    assert_eq!(v["inFlight"]["snapshots"], 1);
    assert_eq!(v["policies"][0]["lastSnapshot"], "2026-06-11T03:00:12Z");
    assert_eq!(
        v["repositories"][1]["problem"],
        "credentials rejected; fix the Secret"
    );
    assert_eq!(v["repositories"][1]["cluster"], "east");
    assert_eq!(v["repositories"][1]["foreignSnapshots"], 3);
    assert_eq!(v["repositories"][1]["discovered"], 17);
    // Unset multi-cluster / catalog fields are elided, not `null`.
    assert!(v["repositories"][0].get("cluster").is_none());
    assert!(v["repositories"][0].get("foreignSnapshots").is_none());
    assert!(v["repositories"][0].get("discovered").is_none());
}
