use super::*;

fn pod(name: &str, ready: &str, deleting: bool) -> Pod {
    let mut pod = serde_json::json!({
        "metadata": { "name": name },
        "status": { "conditions": [
            { "type": "PodScheduled", "status": "True" },
            { "type": "Ready", "status": ready },
        ]},
    });
    if deleting {
        pod["metadata"]["deletionTimestamp"] = "2026-01-01T00:00:00Z".into();
    }
    serde_json::from_value(pod).expect("pod")
}

#[test]
fn ready_pod_skips_pods_that_are_starting_or_going_away() {
    assert_eq!(ready_pod(&[]), None);
    assert_eq!(ready_pod(&[pod("starting", "False", false)]), None);
    assert_eq!(ready_pod(&[pod("old", "True", true)]), None);
    let pods = [pod("old", "True", true), pod("new", "True", false)];
    assert_eq!(ready_pod(&pods).as_deref(), Some("new"));
}

/// Two logins with one Secret or one kopia user would share passwords and snapshots.
#[test]
fn logins_are_distinct() {
    for (i, a) in KopiaLogin::ALL.into_iter().enumerate() {
        for b in KopiaLogin::ALL.into_iter().skip(i + 1) {
            assert_ne!(a.user(), b.user());
            assert_ne!(a.password(), b.password());
            assert_ne!(a.secret_name(), b.secret_name());
        }
    }
}

/// A login name the CRD refuses would fail every scenario at admission.
#[test]
fn logins_are_accepted_by_the_api() {
    for login in KopiaLogin::ALL {
        kopiur_api::backend::ServerLogin::new(login.username(), LOGIN_HOSTNAME)
            .expect("valid login");
    }
}

#[test]
fn url_is_already_in_the_apis_normal_form() {
    let url = kopiur_api::backend::ServerUrl::parse(consts::KOPIA_SERVER_URL).expect("valid url");
    assert_eq!(url.as_str(), consts::KOPIA_SERVER_URL);
}

/// Scenarios compare identities as kopia prints them.
#[test]
fn a_listed_snapshot_is_read_as_kopia_names_it() {
    let entry = serde_json::json!({
        "id": "0123abcd",
        "source": { "host": "laptop", "userName": "alice", "path": "/home/alice" },
        "description": "",
    });
    let snapshot = ServerSnapshot::parse(&entry).expect("complete");
    assert_eq!(snapshot.id, "0123abcd");
    assert_eq!(snapshot.identity, "alice@laptop:/home/alice");
    ServerSnapshot::parse(&serde_json::json!({ "id": "x" })).expect_err("no source");
}
