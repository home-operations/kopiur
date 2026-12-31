//! What the console is told about repositories behind a kopia server.

use super::*;

fn server_repository(snapshot_identity: &str) -> Value {
    object(
        "Repository",
        "media",
        "nas",
        json!({ "backend": { "kopiaServer": {
            "url": "https://Kopia.example.com:51515/",
            "login": {
                "username": "kopiur", "hostname": "home",
                "passwordSecretRef": { "name": "top-secret-login", "key": "top-secret-key" },
            },
            "snapshotIdentity": snapshot_identity,
        } } }),
        json!({ "phase": "Ready" }),
    )
}

fn direct_repository(name: &str, server: Value) -> Value {
    object(
        "Repository",
        "media",
        name,
        json!({
            "backend": { "s3": { "bucket": "b" } },
            "encryption": { "passwordSecretRef": { "name": "pw" } },
            "server": server,
        }),
        json!({ "phase": "Ready" }),
    )
}

/// What a snapshot is recorded as under the login, for a policy that calls itself
/// `pg@billing:/pvc/data`.
fn recorded() -> Value {
    json!({ "username": "kopiur", "hostname": "home", "sourcePath": "/billing/pg/pvc/data" })
}

fn snapshot() -> Value {
    object(
        "Snapshot",
        "media",
        "s1",
        json!({ "policyRef": { "name": "nightly" } }),
        json!({
            "phase": "Succeeded",
            "snapshot": { "kopiaSnapshotID": "k1", "identity": recorded() },
            "resolved": { "repository": { "kind": "Repository", "name": "nas" } },
        }),
    )
}

#[tokio::test]
async fn a_repository_row_says_how_it_is_reached() {
    let url = apiserver(vec![(
        "/repositories",
        Reply::Items(vec![
            server_repository("PerPolicy"),
            direct_repository("plain", Value::Null),
            direct_repository("web", json!({})),
        ]),
    )])
    .await;
    let rows = ok(&url, "/repositories").await;
    let access = |name: &str| {
        let row = rows.as_array().unwrap().iter().find(|r| r["name"] == name);
        row.unwrap()["access"].clone()
    };
    assert_eq!(
        access("nas"),
        json!({ "kopiaServer": {
            "url": "https://kopia.example.com:51515", "login": "kopiur@home",
        } })
    );
    assert_eq!(access("plain"), "direct");
    assert_eq!(access("web"), "hostsWebUi");
    // Which Secret holds the password is not the console's to say.
    assert!(!rows.to_string().contains("top-secret"), "{rows}");
}

/// The operator parks such a repository. Its URL is not repeated, because it may
/// hold a password somebody put there by mistake.
#[tokio::test]
async fn a_malformed_server_address_is_left_out() {
    let mut repo = server_repository("PerPolicy");
    repo["spec"]["backend"]["kopiaServer"]["url"] = json!("https://me:hunter2@kopia:51515");
    let url = apiserver(vec![("/repositories", Reply::Items(vec![repo]))]).await;
    let rows = ok(&url, "/repositories").await;
    assert_eq!(
        rows[0]["access"],
        json!({ "kopiaServer": { "login": "kopiur@home" } })
    );
    assert!(!rows.to_string().contains("hunter2"), "{rows}");
}

#[tokio::test]
async fn snapshots_under_a_shared_login_name_their_policy_on_every_screen() {
    let restore = object(
        "Restore",
        "media",
        "r1",
        json!({
            "source": { "snapshotRef": { "name": "s1" } },
            "target": { "pvcRef": { "name": "data" } },
        }),
        json!({ "phase": "Completed", "resolved": {
            "kopiaSnapshotID": "k1",
            "identity": recorded(),
            "repository": { "kind": "Repository", "name": "nas" },
        } }),
    );
    let mut policy = policy(json!([{ "kind": "Repository", "name": "nas" }]));
    policy["status"] = json!({ "resolved": { "identity": {
        "username": "pg", "hostname": "billing", "sourcePath": "/pvc/data",
    } } });
    let (shown, stored) = ("pg@billing:/pvc/data", "kopiur@home:/billing/pg/pvc/data");
    // With the login mode, with the ordinary one, and when the caller may not read
    // the repository: then only what is recorded is known.
    for (repository, identity, recorded_identity) in [
        (
            Reply::Object(server_repository("Login")),
            shown,
            json!(stored),
        ),
        (
            Reply::Object(server_repository("PerPolicy")),
            stored,
            Value::Null,
        ),
        (Reply::Refused, stored, Value::Null),
    ] {
        let url = apiserver(vec![
            ("/repositories/nas", repository),
            ("/snapshots", Reply::Items(vec![snapshot()])),
            ("/snapshots/s1", Reply::Object(snapshot())),
            ("/restores/r1", Reply::Object(restore.clone())),
            ("/snapshotpolicies/nightly", Reply::Object(policy.clone())),
        ])
        .await;
        let page = ok(&url, "/snapshots").await;
        let detail = ok(&url, "/snapshots/media/s1").await;
        let policy = ok(&url, "/policies/media/nightly").await;
        for row in [
            &page["items"][0],
            &detail["row"],
            &policy["recentSnapshots"][0],
        ] {
            assert_eq!(row["identity"], identity, "{row}");
            assert_eq!(row["recordedIdentity"], recorded_identity, "{row}");
        }
        let source = &ok(&url, "/restores/media/r1").await["source"];
        assert_eq!(source["identity"], identity);
        assert_eq!(source["recordedIdentity"], recorded_identity);
        // The policy always knows its own name; what is recorded needs the repository.
        assert_eq!(policy["identity"], shown);
        assert_eq!(policy["recordedIdentity"], recorded_identity);
    }
}
