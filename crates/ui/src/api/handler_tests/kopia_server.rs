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

/// Snapshot `i` of many, each in a repository of its own, newest first.
fn snapshot_in_its_own_repository(i: usize) -> Value {
    let mut snap = snapshot();
    snap["metadata"]["name"] = json!(format!("s{i:03}"));
    snap["status"]["resolved"]["repository"]["name"] = json!(format!("r{i:03}"));
    snap["status"]["timing"] =
        json!({ "startTime": format!("2026-01-01T{:02}:{:02}:00Z", 23 - i / 60, 59 - i % 60) });
    snap
}

/// The names of the repositories that were read, in order of name.
fn names(reads: &RepositoryReads) -> Vec<String> {
    let mut names: Vec<String> = reads
        .paths
        .lock()
        .unwrap()
        .iter()
        .filter_map(|p| p.rsplit('/').next().map(str::to_string))
        .collect();
    names.sort();
    names
}

/// With the cache off every repository is a request to the API server, so only the
/// rows that are returned may cost one.
#[tokio::test]
async fn a_page_reads_only_the_repositories_of_its_own_rows() {
    let many: Vec<Value> = (0..200).map(snapshot_in_its_own_repository).collect();
    for (query, wanted) in [
        ("?limit=3", ["r000", "r001", "r002"]),
        ("?limit=3&offset=10", ["r010", "r011", "r012"]),
        ("?limit=3&sort=-snapshot", ["r197", "r198", "r199"]),
    ] {
        let reads = Arc::<RepositoryReads>::default();
        let url = logging_apiserver(
            vec![
                ("/snapshots", Reply::Items(many.clone())),
                // Every one of them refused but `r001`.
                ("r001", Reply::Object(server_repository_named("r001"))),
                ("repositories/", Reply::Refused),
            ],
            reads.clone(),
        )
        .await;
        let page = ok(&url, &format!("/snapshots{query}")).await;
        assert_eq!(page["total"], 200, "{query}");
        assert_eq!(page["items"].as_array().unwrap().len(), 3, "{query}");
        assert_eq!(names(&reads), wanted, "{query}");
    }
}

fn server_repository_named(name: &str) -> Value {
    let mut repo = server_repository("Login");
    repo["metadata"]["name"] = json!(name);
    repo
}

/// Rows that share a repository share its read, and a page of many repositories
/// neither reads them one after the other nor all at once.
#[tokio::test]
async fn repositories_are_read_once_each_and_a_few_at_a_time() {
    let shared = (0..40).map(|i| {
        let mut snap = snapshot_in_its_own_repository(i);
        snap["status"]["resolved"]["repository"]["name"] = json!(format!("r{:03}", i % 20));
        snap
    });
    let repositories: Vec<String> = (0..20).map(|i| format!("r{i:03}")).collect();
    let mut replies = vec![("/snapshots", Reply::Items(shared.collect()))];
    for name in &repositories {
        replies.push((name, Reply::Object(server_repository_named(name))));
    }
    let reads = Arc::<RepositoryReads>::default();
    let url = logging_apiserver(replies, reads.clone()).await;
    let page = ok(&url, "/snapshots?limit=40").await;
    assert_eq!(names(&reads), repositories);
    let most = reads.most_open.load(Ordering::SeqCst);
    assert!((2..=8).contains(&most), "{most} reads at once");
    for row in page["items"].as_array().unwrap() {
        assert_eq!(row["identity"], "pg@billing:/pvc/data", "{row}");
    }
}

/// A policy's page shows its newest snapshots, so the rest of the namespace is none
/// of its business.
#[tokio::test]
async fn a_policys_page_reads_only_what_its_recent_snapshots_need() {
    let many: Vec<Value> = (0..200)
        .map(|i| {
            let mut snap = snapshot_in_its_own_repository(i);
            if i % 2 == 1 {
                snap["spec"]["policyRef"]["name"] = json!("another");
            }
            snap
        })
        .collect();
    let policy = policy(json!([{ "kind": "Repository", "name": "nas" }]));
    let reads = Arc::<RepositoryReads>::default();
    let url = logging_apiserver(
        vec![
            ("/snapshots", Reply::Items(many)),
            ("/snapshotpolicies/nightly", Reply::Object(policy)),
            ("repositories/", Reply::Refused),
        ],
        reads.clone(),
    )
    .await;
    let detail = ok(&url, "/policies/media/nightly").await;
    let shown: Vec<String> = detail["recentSnapshots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["name"].as_str().unwrap().replace('s', "r"))
        .collect();
    assert!(!shown.is_empty() && shown.len() < 100, "{shown:?}");
    assert_eq!(names(&reads), shown);
}
