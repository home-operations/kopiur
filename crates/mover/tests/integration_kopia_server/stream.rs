//! Stream sources through a server. The mover's stream runs exec into a workload pod, so
//! this drives the kopia half of them, with the same calls.

use std::collections::BTreeMap;

use kopiur_kopia::{
    KopiaClient, ServerConnect, SnapshotCreateOutcome, StdinOutcome, StdinSnapshot, StdinWriter,
};
use tokio::io::AsyncWriteExt;

use crate::server::{LOGIN, Server, password};

#[tokio::test]
async fn a_stream_round_trips() {
    let server = Server::start(&[]);
    let session = KopiaClient::builder()
        .env("KOPIA_PASSWORD", password(LOGIN))
        .env("KOPIA_CONFIG_PATH", server.path("stream/repository.config"))
        .env("KOPIA_CACHE_DIRECTORY", server.path("stream/cache"))
        .env("KOPIA_LOG_DIR", server.path("stream/logs"))
        .build()
        .repository_connect_server(
            &ServerConnect {
                url: server.url().to_string(),
                fingerprint: Some(server.fingerprint().to_string()),
                username: "kopiur".into(),
                hostname: "home".into(),
            },
            Default::default(),
        )
        .await
        .expect("log in");
    let outcome = session
        .snapshot_create_stdin_outcome_with(
            StdinSnapshot {
                source_path: "/stream/dump.sql",
                stdin_file: "dump.sql",
                tags: &BTreeMap::new(),
                override_source: Some("kopiur@home:/ns/app/stream/dump.sql"),
                opts: &Default::default(),
                finalize_timeout: None,
            },
            async |stdin: &mut StdinWriter<'_>| {
                stdin
                    .write_all(b"select 1;\n")
                    .await
                    .expect("write to kopia");
                Ok(StdinOutcome::Commit { bytes: 10 })
            },
        )
        .await
        .expect("the snapshot is taken");
    assert!(matches!(outcome, SnapshotCreateOutcome::Created(_)));

    let listing = session.snapshot_list_all().await.expect("list");
    let root = &listing[0].root_entry.as_ref().expect("a root entry").obj;
    let mut restored = Vec::new();
    session
        .show_to(&format!("{root}/dump.sql"), None, &mut restored)
        .await
        .expect("read it back");
    assert_eq!(restored, b"select 1;\n");
}
