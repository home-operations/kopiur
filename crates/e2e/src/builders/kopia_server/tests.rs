use super::*;
use serde_json::Value;

fn script() -> String {
    setup_script("/d", "bb", "kopia")
}

fn line_of(script: &str, needle: &str) -> usize {
    script
        .lines()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no {needle:?} in:\n{script}"))
}

/// A rule added before `acl enable` replaces kopia's defaults and locks the other
/// logins out.
#[test]
fn acls_are_enabled_before_the_first_rule() {
    let script = script();
    assert!(line_of(&script, "server acl enable") < line_of(&script, "server acl add"));
}

#[test]
fn every_login_is_registered_and_only_per_policy_gets_rules() {
    let script = script();
    for login in KopiaLogin::ALL {
        let user = login.user();
        line_of(&script, &format!("server user add {user} "));
        let rules: Vec<_> = script
            .lines()
            .filter(|l| l.contains("acl add") && l.contains(&format!("--user={user} ")))
            .collect();
        let expected: &[&str] = match login {
            KopiaLogin::PerPolicy => &["type=snapshot", "type=policy"],
            KopiaLogin::OwnIdentity | KopiaLogin::MissingGrants => &[],
        };
        assert_eq!(rules.len(), expected.len(), "{user}: {rules:?}");
        for (rule, target) in rules.iter().zip(expected) {
            assert!(rule.contains("--access=FULL"), "{rule}");
            assert!(rule.ends_with(target), "{rule}");
        }
    }
}

/// The marker must be written last, or a setup that was cut short would count as done.
#[test]
fn setup_is_marked_done_at_the_very_end() {
    let script = script();
    assert_eq!(script.lines().last(), Some(": > /d/setup-done"));
    assert!(line_of(&script, "exit 0") < line_of(&script, "rm -rf"));
}

#[test]
fn certificate_names_the_host_in_the_url() {
    let host = consts::KOPIA_SERVER_URL
        .strip_prefix("https://")
        .and_then(|rest| rest.strip_suffix(&format!(":{}", consts::KOPIA_SERVER_PORT)))
        .expect("https://host:port");
    assert!(kopia_server_san_names().iter().any(|n| n == host));
}

#[test]
fn deployment_and_service_agree() {
    let deployment =
        serde_json::to_value(kopia_server_deployment(consts::OPERATOR_NS)).expect("json");
    let service = serde_json::to_value(kopia_server_service(consts::OPERATOR_NS)).expect("json");
    let at = |v: &Value, path: &str| v.pointer(path).cloned().unwrap_or_else(|| panic!("{path}"));
    let pod = at(&deployment, "/spec/template/spec");

    assert_eq!(
        at(&service, "/spec/selector"),
        at(&deployment, "/spec/template/metadata/labels")
    );
    assert_eq!(
        at(&service, "/spec/ports/0/targetPort"),
        at(&pod, "/containers/0/readinessProbe/tcpSocket/port")
    );
    // The mover-slow entrypoint would sleep for a minute first.
    assert_eq!(at(&pod, "/containers/0/command/0"), consts::KOPIA_BIN);
    assert_eq!(at(&pod, "/containers/0/image"), consts::SLOW_MOVER_IMAGE);
    // An exec'd kopia opens the repository the setup created.
    assert_eq!(
        at(&pod, "/containers/0/env"),
        at(&pod, "/initContainers/0/env")
    );
}

/// Its own storage: none of the PVCs or passwords the other fixtures use.
#[test]
fn repository_is_its_own() {
    let deployment = serde_json::to_string(&kopia_server_deployment("ns")).expect("json");
    assert!(deployment.contains(consts::PVC_KOPIA_SERVER));
    assert!(!deployment.contains(consts::KOPIA_PASSWORD));
    assert!(!deployment.contains("hostPath"));
}
