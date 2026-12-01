use super::*;

// --- plan_server ---

#[test]
fn plan_ensure_when_desired_and_none_observed() {
    assert_eq!(
        plan_server(Some("ns"), None),
        ServerAction::Ensure {
            namespace: "ns".into()
        }
    );
}

#[test]
fn plan_ensure_when_namespace_unchanged() {
    assert_eq!(
        plan_server(Some("ns"), Some("ns")),
        ServerAction::Ensure {
            namespace: "ns".into()
        }
    );
}

#[test]
fn plan_migrate_when_namespace_changed() {
    assert_eq!(
        plan_server(Some("new"), Some("old")),
        ServerAction::Migrate {
            from: "old".into(),
            to: "new".into()
        }
    );
}

#[test]
fn plan_teardown_when_disabled_but_observed() {
    assert_eq!(
        plan_server(None, Some("old")),
        ServerAction::Teardown {
            namespace: "old".into()
        }
    );
}

#[test]
fn plan_noop_when_nothing_desired_or_observed() {
    assert_eq!(plan_server(None, None), ServerAction::Noop);
}
