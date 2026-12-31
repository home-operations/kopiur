//! Real kopia: what is left after a failed `snapshot create` (#933), and what a
//! `snapshot migrate` that exits 0 says about files it could not read (#934).
//!
//! ```text
//! cargo test -p kopiur-kopia --features integration --test integration_failed_runs
//! ```

#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::Path;

use kopiur_kopia::{
    ConnectOptions, ConnectSpec, KopiaClient, KopiaError, MigrateSources, PolicyArgs,
    SnapshotMigrateOptions,
};

fn client(dir: &Path) -> KopiaClient {
    KopiaClient::builder()
        .binary("kopia")
        .env("KOPIA_PASSWORD", "test1234")
        .env("KOPIA_CONFIG_PATH", config(dir))
        .env("KOPIA_LOG_DIR", dir.join("logs").display().to_string())
        .env("XDG_CACHE_HOME", dir.join("xdg").display().to_string())
        .env_remove("KOPIA_CACHE_DIRECTORY")
        .build()
}

fn config(dir: &Path) -> String {
    dir.join("repository.config").display().to_string()
}

fn repo(dir: &Path) -> ConnectSpec {
    ConnectSpec::Filesystem {
        path: dir.join("repo"),
    }
}

async fn create_repo(dir: &Path) -> KopiaClient {
    std::fs::create_dir_all(dir.join("repo")).unwrap();
    let client = client(dir);
    client
        .repository_create(&repo(dir), Default::default(), &Default::default())
        .await
        .expect("repository create");
    client
}

/// A socket kopia is told not to ignore is a fatal file error for any user, root
/// included, which an unreadable directory is not.
#[tokio::test]
#[cfg_attr(not(feature = "integration"), ignore)]
async fn a_failed_create_leaves_no_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let client = create_repo(dir.path()).await;
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::write(data.join("ok"), "readable").unwrap();
    let source = data.to_str().unwrap();
    let healthy = client
        .snapshot_create(source, &BTreeMap::new(), Some("u@h:/data"))
        .await
        .expect("healthy snapshot");

    let _socket = std::os::unix::net::UnixListener::bind(data.join("s")).unwrap();
    client
        .policy_set(
            "u@h:/data",
            &PolicyArgs {
                ignore_unknown_types: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    for attempt in 0..3 {
        let err = client
            .snapshot_create(source, &BTreeMap::new(), Some("u@h:/data"))
            .await
            .expect_err("a fatal file error fails the create");
        assert!(
            matches!(&err, KopiaError::NonZeroExit { stderr_tail, .. }
                if stderr_tail.contains("fatal error")),
            "attempt {attempt}: {err}"
        );
    }
    let left: Vec<String> = client
        .snapshot_list_all_with_incomplete()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(left, [healthy.id], "only the healthy snapshot is left");
}

/// The wording [`KopiaClient::snapshot_migrate`] filters for comes from kopia, so
/// this pins it to the real binary.
#[tokio::test]
#[cfg_attr(not(feature = "integration"), ignore)]
async fn a_migrate_that_cannot_read_the_source_reports_why() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let source = create_repo(src.path()).await;
    let data = src.path().join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::write(data.join("f"), "content that will go missing").unwrap();
    source
        .snapshot_create(data.to_str().unwrap(), &BTreeMap::new(), Some("u@h:/data"))
        .await
        .expect("source snapshot");
    source
        .repository_connect_with(
            &repo(src.path()),
            Default::default(),
            ConnectOptions {
                readonly: true,
                persist_credentials: true,
            },
        )
        .await
        .unwrap();
    // Lose the file contents (`p` packs), keep the metadata (`q` packs).
    std::fs::remove_dir_all(src.path().join("repo/p")).expect("the pack directory exists");
    std::fs::remove_dir_all(src.path().join("xdg")).expect("the cache would hide the loss");

    let dest = create_repo(dst.path()).await;
    let report = dest
        .snapshot_migrate(&SnapshotMigrateOptions {
            source_config_path: config(src.path()),
            sources: MigrateSources::All,
            latest_only: false,
            parallel: None,
        })
        .await
        .expect("kopia exits 0 all the same");
    assert!(
        report.problems.iter().any(|p| p.contains("BLOB not found")),
        "{:?}",
        report.problems
    );
    // The copy without that file is saved as if it were complete.
    let copies = dest.snapshot_list_all().await.unwrap();
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].unreadable_entries(), 1, "{copies:?}");
}
