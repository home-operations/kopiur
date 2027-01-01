//! `KopiaClient`'s server sessions against a real server.
//!
//! The rest of this suite pins kopia's behaviour with raw argv. These tests check that
//! the typed client asks for that behaviour and reads the answers correctly.

use kopiur_kopia::{
    CacheTuning, KopiaClient, KopiaErrorClass, PolicyArgs, ServerConnect, ServerDenial, env,
};

use crate::fixture::{ALICE, KopiaServer, password_of, path_str};

/// A typed client with its own state inside the server's tempdir.
fn typed(server: &KopiaServer, name: &str, password: &str) -> KopiaClient {
    let dir = server.dir.path().join(name);
    std::fs::create_dir_all(&dir).expect("create client dir");
    KopiaClient::builder()
        .env("HOME", path_str(&dir))
        .env(env::PASSWORD_ENV, password)
        .env(
            env::CONFIG_PATH_ENV,
            path_str(&dir.join("repository.config")),
        )
        .env(env::CACHE_DIRECTORY_ENV, path_str(&dir.join("cache")))
        .env(env::LOG_DIR_ENV, path_str(&dir.join("logs")))
        .build()
}

fn alice(server: &KopiaServer) -> ServerConnect {
    ServerConnect {
        url: server.url.clone(),
        fingerprint: Some(server.fingerprint.clone()),
        username: "alice".into(),
        hostname: "home".into(),
    }
}

/// Every verb a snapshot's life needs, under the login's own identity.
#[tokio::test]
async fn a_write_session_carries_a_snapshot_through_its_life() {
    let server = KopiaServer::start();
    let session = typed(&server, "typed", &password_of(ALICE))
        .repository_connect_server(&alice(&server), CacheTuning::default())
        .await
        .expect("connect");
    let status = session.repository_status().await.expect("status");
    assert_eq!(status.unique_id_hex, "", "a server reports no unique ID");

    let identity = "alice@home:/data";
    let policy = PolicyArgs {
        keep_latest: Some(7),
        ..Default::default()
    };
    session.policy_set(identity, &policy).await.expect("policy");
    let shown = session.policy_show(identity).await.expect("policy show");
    assert_eq!(shown["retention"]["keepLatest"], 7);

    let created = session
        .snapshot_create(&server.source(), &Default::default(), Some(identity))
        .await
        .expect("create");
    assert_eq!(created.source.identity(), identity);
    // Pinning rewrites the manifest under a new ID.
    session
        .snapshot_pin(&created.id, "keep")
        .await
        .expect("pin");
    let listed = session.snapshot_list_all().await.expect("list");
    let [pinned] = &listed[..] else {
        panic!("one snapshot expected: {listed:?}");
    };

    let target = server.path("restored");
    session
        .snapshot_restore(&pinned.id, &target)
        .await
        .expect("restore");
    let restored = std::fs::read_to_string(format!("{target}/hello.txt")).expect("restored file");
    assert_eq!(restored, "hello from kopia\n");

    session.snapshot_delete(&pinned.id).await.expect("delete");
    assert!(session.snapshot_list_all().await.expect("list").is_empty());
    session
        .snapshot_delete(&pinned.id)
        .await
        .expect("deleting a missing snapshot is a success here too");
}

/// A read session serves the verbs a restore and a browse need.
#[tokio::test]
async fn a_read_session_lists_and_restores() {
    let server = KopiaServer::start();
    let id = server
        .login(ALICE)
        .snapshot(&server.source(), "alice@home:/data");

    let session = typed(&server, "typed", &password_of(ALICE))
        .repository_connect_server_readonly(&alice(&server), CacheTuning::default())
        .await
        .expect("connect");
    let listed = session.snapshot_list(None).await.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id);
    let target = server.path("restored");
    session
        .snapshot_restore(&id, &target)
        .await
        .expect("restore");
    assert!(
        std::path::Path::new(&target)
            .join("sub/nested.txt")
            .exists()
    );
}

/// Each way a server turns a login away gets the class that names its fix.
#[tokio::test]
async fn refusals_are_classified() {
    let mut server = KopiaServer::start();
    let good = alice(&server);
    let cache = CacheTuning::default();

    let wrong_password = typed(&server, "wrong-password", "nope")
        .repository_connect_server(&good, cache)
        .await
        .expect_err("wrong password");
    assert_eq!(wrong_password.class(), KopiaErrorClass::ServerAccessDenied);
    assert_eq!(wrong_password.server_denial(), Some(ServerDenial::Login));

    let client = typed(&server, "typed", &password_of(ALICE));
    let pinned_to_another = ServerConnect {
        fingerprint: Some("cd".repeat(32)),
        ..good.clone()
    };
    let untrusted = client
        .repository_connect_server(&pinned_to_another, cache)
        .await
        .expect_err("wrong fingerprint");
    assert_eq!(
        untrusted.class(),
        KopiaErrorClass::ServerCertificateUntrusted
    );

    let session = client
        .repository_connect_server(&good, cache)
        .await
        .expect("connect");
    let foreign = session
        .policy_set(
            "app@ns:/data",
            &PolicyArgs {
                keep_latest: Some(1),
                ..Default::default()
            },
        )
        .await
        .expect_err("no access rule covers another identity");
    assert_eq!(foreign.class(), KopiaErrorClass::ServerAccessDenied);
    assert_eq!(foreign.server_denial(), Some(ServerDenial::AccessRule));

    server.stop();
    let outage = session.repository_status().await.expect_err("stopped");
    assert_eq!(outage.class(), KopiaErrorClass::RepositoryUnavailable);
    assert!(outage.class().is_retryable());
}
