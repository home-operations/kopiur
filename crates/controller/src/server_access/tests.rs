use serde_json::json;

use super::*;
use crate::test_fixtures::{direct_repo, server_repo};

fn failure(class: &str, stderr: &str) -> FailureBlock {
    serde_json::from_value(json!({ "kopiaErrorClass": class, "message": "m",
        "stderrTail": stderr, "retryRecommended": false }))
    .unwrap()
}

#[test]
fn only_a_read_only_server_is_refused_here() {
    use RepositoryMode::{ReadOnly, ReadWrite};
    let direct = direct_repo().route().unwrap();
    let server = server_repo("PerPolicy").route().unwrap();
    for (route, mode, want) in [
        (&direct, ReadWrite, KopiaWrites::UpToKopia),
        (&direct, ReadOnly, KopiaWrites::UpToKopia),
        (&server, ReadWrite, KopiaWrites::UpToKopia),
        (&server, ReadOnly, KopiaWrites::RefusedHere),
    ] {
        assert_eq!(KopiaWrites::in_repository(route, mode), want, "{mode:?}");
    }
}

/// The login, the identity it was refused for, and both commands, each exact.
#[test]
fn a_missing_rule_names_who_whom_and_how() {
    let route = server_repo("PerPolicy").route().unwrap();
    let denied = failure("ServerAccessDenied", "error writing policy: access denied");
    let message =
        refusal_message(&route, Some("pg@billing:/pvc/data"), Some(&denied)).expect("a refusal");
    for part in [
        "the login kopiur@cluster-a work as pg@billing:/pvc/data",
        "`kopia server acl add --user kopiur@cluster-a --access FULL --target type=snapshot`",
        "`kopia server acl add --user kopiur@cluster-a --access FULL --target type=policy`",
        "`kopia server refresh`",
        "snapshotIdentity: Login",
    ] {
        assert!(message.contains(part), "{part}: {message}");
    }
    // Nothing of kopia's own output, which changes from run to run.
    let other = failure("ServerAccessDenied", "other text: access denied");
    let again = refusal_message(&route, Some("pg@billing:/pvc/data"), Some(&other));
    assert_eq!(again, Some(message));
}

#[test]
fn a_refused_login_is_not_told_to_add_rules() {
    let login = failure(
        "ServerAccessDenied",
        "unable to initialize session: rpc error: code = PermissionDenied desc = access denied",
    );
    for mode in ["PerPolicy", "Login"] {
        let route = server_repo(mode).route().unwrap();
        let message = refusal_message(&route, None, Some(&login)).unwrap();
        assert!(message.contains("kopiur@cluster-a"), "{message}");
        assert!(message.contains("password"), "{message}");
        assert!(!message.contains("acl add"), "{message}");
    }
}

#[test]
fn login_mode_needs_no_rules_of_its_own() {
    let denied = failure("ServerAccessDenied", "access denied");
    let route = server_repo("Login").route().unwrap();
    let message = refusal_message(&route, Some("kopiur@cluster-a:/x"), Some(&denied)).unwrap();
    assert!(!message.contains("acl add"), "{message}");
    assert!(message.contains("kopia server acl list"), "{message}");
}

#[test]
fn other_failures_and_direct_storage_say_nothing_here() {
    let server = server_repo("PerPolicy").route().unwrap();
    let direct = direct_repo().route().unwrap();
    let denied = failure("ServerAccessDenied", "access denied");
    let outage = failure("RepositoryUnavailable", "connection refused");
    assert_eq!(refusal_message(&server, None, Some(&outage)), None);
    assert_eq!(refusal_message(&server, None, None), None);
    assert_eq!(refusal_message(&direct, None, Some(&denied)), None);
}
