//! Real-kopia proof that a replication or seed keeps every copy it made (#935).
//!
//! Gated like `integration_verify_coverage`: `#[ignore]` unless the
//! `integration` feature is on. Needs only a `kopia` on `PATH`, no cluster.
//!
//! ```text
//! cargo test -p kopiur-mover --features integration --test integration_replication_retention
//! ```
//!
//! kopia deletes copies when an upload checkpoint, 45 minutes into a migrate,
//! applies the destination's retention. `snapshot migrate` has no flag to
//! shorten that interval, so `snapshot expire --all --delete` stands in for it:
//! both end in the same `ApplyRetentionPolicy` call. The control test shows that
//! it does delete copies without the pin.

#![cfg(unix)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use kopiur_kopia::{
    ConnectOptions, ConnectSpec, DirectClient, DirectReadClient, KopiaClient, KopiaClientBuilder,
    MigrateSources, PolicyArgs, SnapshotCreateOptions, SnapshotMigrateOptions,
};
use kopiur_mover::replicate::{
    IdentityTriple, PolicyCopyScope, prepare_destination_policies, select_identities,
};
use kopiur_mover::workspec::{KOPIA_KEEP_MAX, PolicyCopyModeSpec};

const IDENTITY: &str = "app@ns:/pvc/data";
/// More than kopia's default retention keeps of snapshots seconds apart.
const SNAPSHOTS: usize = 13;

fn builder(dir: &Path, password: &str) -> KopiaClientBuilder {
    KopiaClient::builder()
        .binary("kopia")
        .env("KOPIA_PASSWORD", password)
        .env("KOPIA_CONFIG_PATH", config(dir))
        .env("KOPIA_LOG_DIR", dir.join("logs").display().to_string())
        // Never KOPIA_CACHE_DIRECTORY: it breaks migrate's source open.
        .env("XDG_CACHE_HOME", dir.join("xdg").display().to_string())
        .env_remove("KOPIA_CACHE_DIRECTORY")
}

fn config(dir: &Path) -> String {
    dir.join("repository.config").display().to_string()
}

async fn create_repo(dir: &Path, password: &str) -> DirectClient {
    let client = builder(dir, password).build();
    std::fs::create_dir_all(dir.join("repo")).unwrap();
    client
        .repository_create(&repo(dir), Default::default(), &Default::default())
        .await
        .expect("repository create")
}

fn repo(dir: &Path) -> ConnectSpec {
    ConnectSpec::Filesystem {
        path: dir.join("repo"),
    }
}

/// A source with [`SNAPSHOTS`] snapshots one second apart, whose policies would
/// expire nearly all of them, reconnected the way the mover connects a source.
async fn source(dir: &Path) -> DirectReadClient {
    let client = create_repo(dir, "source-pass").await;
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    // As a Kopiur backup would: keep everything while the history is built.
    let keep_all = kopiur_mover::workspec::retention_pin_policy();
    client.policy_set("app@ns", &keep_all).await.unwrap();
    for i in 0..SNAPSHOTS {
        std::fs::write(data.join("f"), format!("version {i}")).unwrap();
        let opts = SnapshotCreateOptions {
            extra_args: vec![
                "--start-time".into(),
                format!("2026-01-01 00:00:{i:02} UTC"),
                "--end-time".into(),
                format!("2026-01-01 00:01:{i:02} UTC"),
            ],
            ..Default::default()
        };
        client
            .snapshot_create_with(
                data.to_str().unwrap(),
                &BTreeMap::new(),
                Some(IDENTITY),
                &opts,
            )
            .await
            .expect("source snapshot");
    }
    let destructive = PolicyArgs {
        keep_latest: Some(2),
        keep_hourly: Some(0),
        keep_daily: Some(0),
        keep_weekly: Some(0),
        keep_monthly: Some(0),
        keep_annual: Some(0),
        ignore: vec!["*.tmp".into()],
        ..Default::default()
    };
    for target in ["app@ns", IDENTITY] {
        client.policy_set(target, &destructive).await.unwrap();
    }
    builder(dir, "source-pass")
        .build()
        .repository_connect_readonly_with(
            &repo(dir),
            Default::default(),
            ConnectOptions {
                persist_credentials: true,
            },
        )
        .await
        .expect("read-only source connect")
}

async fn migrate(source_dir: &Path, dest: &DirectClient) {
    let report = dest
        .snapshot_migrate(&SnapshotMigrateOptions {
            source_config_path: config(source_dir),
            sources: MigrateSources::All,
            latest_only: false,
            parallel: None,
        })
        .await
        .expect("migrate");
    assert_eq!(report, Default::default(), "a healthy migrate is quiet");
}

/// What a checkpoint does to the copies, then how many are left.
async fn copies_after_retention(dest: &DirectClient) -> usize {
    dest.snapshot_expire(true).await.expect("expire");
    dest.snapshot_list_all().await.expect("list").len()
}

async fn prepare(source: &DirectReadClient, dest: &DirectClient, mode: PolicyCopyModeSpec) {
    let list = source.snapshot_list_all().await.expect("source list");
    let selected: BTreeSet<IdentityTriple> = select_identities(&[], &[], &list);
    assert_eq!(selected.len(), 1);
    prepare_destination_policies(source, dest, mode, PolicyCopyScope::AllPolicies, &selected)
        .await
        .expect("prepare destination policies");
}

/// Control: without the pin, the destination's defaults delete copies. If this
/// stops failing, the tests below prove nothing.
#[tokio::test]
#[cfg_attr(not(feature = "integration"), ignore)]
async fn without_the_pin_kopia_deletes_copies() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    source(src.path()).await;
    let dest = create_repo(dst.path(), "dest-pass").await;
    migrate(src.path(), &dest).await;
    assert_eq!(dest.snapshot_list_all().await.unwrap().len(), SNAPSHOTS);
    assert!(copies_after_retention(&dest).await < SNAPSHOTS);
}

#[tokio::test]
#[cfg_attr(not(feature = "integration"), ignore)]
async fn the_pin_keeps_every_copy_and_is_written_once() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let source = source(src.path()).await;
    let dest = create_repo(dst.path(), "dest-pass").await;
    prepare(&source, &dest, PolicyCopyModeSpec::None).await;
    migrate(src.path(), &dest).await;
    assert_eq!(copies_after_retention(&dest).await, SNAPSHOTS);

    let policies = dest.policy_list().await.unwrap();
    let pinned = policies
        .iter()
        .find(|p| p.target_spec() == IDENTITY)
        .expect("pin at the copied path");
    assert_eq!(pinned.retention.all(), [Some(KOPIA_KEEP_MAX); 6]);
    // `none` brought no source policy along, and nothing else was touched.
    assert_eq!(policies.len(), 2, "the pin and the global policy");
    let export = dest.policy_export().await.unwrap();
    assert!(export[IDENTITY]["files"].get("ignore").is_none());

    // A second run finds the pin and writes nothing.
    prepare(&source, &dest, PolicyCopyModeSpec::None).await;
    assert_eq!(dest.policy_export().await.unwrap(), export);
}

/// kopia misreads this username in every policy target that names it, so the pin
/// has to go to the host. What kopia itself reports as effective decides.
#[tokio::test]
#[cfg_attr(not(feature = "integration"), ignore)]
async fn a_username_kopia_cannot_parse_is_still_pinned() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let source = create_repo(src.path(), "source-pass").await;
    let dest = create_repo(dst.path(), "dest-pass").await;
    let selected = BTreeSet::from([("jon@example.com".into(), "h".into(), "/p".into())]);
    prepare_destination_policies(
        &source,
        &dest,
        PolicyCopyModeSpec::None,
        PolicyCopyScope::AllPolicies,
        &selected,
    )
    .await
    .expect("pinned at the host");
    let effective = dest.policy_show("x@h:/p").await.unwrap();
    assert_eq!(effective["retention"]["keepLatest"], KOPIA_KEEP_MAX);

    // No target can name a host with a colon: refuse rather than copy.
    let unreachable = BTreeSet::from([("app".into(), "fe80::1".into(), "/p".into())]);
    let err = prepare_destination_policies(
        &source,
        &dest,
        PolicyCopyModeSpec::None,
        PolicyCopyScope::AllPolicies,
        &unreachable,
    )
    .await
    .expect_err("still exposed");
    assert!(err.to_string().contains("app@fe80::1:/p"), "{err}");
}

/// The source's policies say `keep-latest 2`, at the identity and at the path.
/// That must not come along, while their other settings must.
#[tokio::test]
#[cfg_attr(not(feature = "integration"), ignore)]
async fn copied_policies_never_bring_retention() {
    let src = tempfile::tempdir().unwrap();
    let source = source(src.path()).await;
    for mode in [PolicyCopyModeSpec::Copy, PolicyCopyModeSpec::CopyOverwrite] {
        let dst = tempfile::tempdir().unwrap();
        let dest = create_repo(dst.path(), "dest-pass").await;
        // Twice: the second run meets the policies the first one stored.
        for run in 0..2 {
            prepare(&source, &dest, mode).await;
            migrate(src.path(), &dest).await;
            assert_eq!(
                copies_after_retention(&dest).await,
                SNAPSHOTS,
                "{mode:?}, run {run}"
            );
        }
        let export = dest.policy_export().await.unwrap();
        assert_eq!(
            export[IDENTITY]["files"]["ignore"],
            serde_json::json!(["*.tmp"]),
            "{mode:?}"
        );
        assert_eq!(
            export["app@ns"]["retention"],
            serde_json::json!({}),
            "{mode:?}"
        );
    }
}
