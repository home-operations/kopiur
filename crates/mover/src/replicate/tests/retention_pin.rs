//! The policies a destination needs before a migrate (#935): what is copied,
//! and which targets get the retention pin.

use super::*;
use crate::workspec::{KOPIA_KEEP_MAX, PolicyCopyModeSpec};
use kopiur_kopia::{PolicyEntry, PolicyRetention, SnapshotSource};

fn policy(user: &str, host: &str, path: &str, retention: PolicyRetention) -> PolicyEntry {
    PolicyEntry {
        target: SnapshotSource {
            host: host.into(),
            user_name: user.into(),
            path: path.into(),
        },
        retention,
    }
}

fn pinned() -> PolicyRetention {
    let max = Some(KOPIA_KEEP_MAX);
    PolicyRetention {
        keep_latest: max,
        keep_hourly: max,
        keep_daily: max,
        keep_weekly: max,
        keep_monthly: max,
        keep_annual: max,
    }
}

fn keep_latest(n: i64) -> PolicyRetention {
    PolicyRetention {
        keep_latest: Some(n),
        ..Default::default()
    }
}

/// kopia's default global policy, as in the issue.
fn global() -> PolicyEntry {
    policy("", "", "", keep_latest(10))
}

fn selected(ids: &[(&str, &str, &str)]) -> BTreeSet<IdentityTriple> {
    ids.iter().map(|(u, h, p)| t(u, h, p)).collect()
}

/// The reported setup: only the default global policy, so nothing protects the
/// copies. Two paths of one identity share one target.
#[test]
fn an_unpinned_identity_is_pinned_once_per_user_and_host() {
    let ids = selected(&[
        ("app", "ns", "/pvc/a"),
        ("app", "ns", "/pvc/b"),
        ("db", "ns", "/pvc/a"),
    ]);
    assert_eq!(
        retention_pin_targets(&[global()], &ids),
        ["app@ns", "db@ns"]
    );
}

#[test]
fn a_pinned_identity_is_left_alone() {
    let ids = selected(&[("app", "ns", "/pvc/a")]);
    let defined = [
        global(),
        policy("app", "ns", "", pinned()),
        // The policy a backup writes at its path carries no keep value.
        policy("app", "ns", "/pvc/a", PolicyRetention::default()),
    ];
    assert!(retention_pin_targets(&defined, &ids).is_empty());
}

#[test]
fn a_partial_pin_is_not_a_pin() {
    let ids = selected(&[("app", "ns", "/pvc/a")]);
    let mut partial = pinned();
    partial.keep_annual = None;
    for retention in [partial, keep_latest(5), PolicyRetention::default()] {
        let defined = [policy("app", "ns", "", retention)];
        assert_eq!(retention_pin_targets(&defined, &ids), ["app@ns"]);
    }
}

/// kopia may hold two manifests for one target; either could win.
#[test]
fn every_duplicate_manifest_must_be_pinned() {
    let ids = selected(&[("app", "ns", "/pvc/a")]);
    let defined = [
        policy("app", "ns", "", pinned()),
        policy("app", "ns", "", keep_latest(3)),
    ];
    assert_eq!(retention_pin_targets(&defined, &ids), ["app@ns"]);
}

#[test]
fn a_path_or_parent_policy_with_its_own_retention_is_pinned_too() {
    let ids = selected(&[("app", "ns", "/pvc/a")]);
    let defined = [
        policy("app", "ns", "", pinned()),
        policy("app", "ns", "/", keep_latest(1)),
        policy("app", "ns", "/pvc", keep_latest(2)),
        policy("app", "ns", "/pvc/a", keep_latest(3)),
        // None of these apply to the selected identity.
        policy("app", "ns", "/pvc/ab", keep_latest(4)),
        policy("app", "ns", "/pvc/a/child", keep_latest(5)),
        policy("other", "ns", "/pvc/a", keep_latest(6)),
        policy("app", "elsewhere", "/pvc/a", keep_latest(7)),
        policy("", "ns", "", keep_latest(8)),
    ];
    assert_eq!(
        retention_pin_targets(&defined, &ids),
        ["app@ns:/", "app@ns:/pvc", "app@ns:/pvc/a"]
    );
    let windows = selected(&[("app", "pc", r"C:\data\x")]);
    let defined = [
        policy("app", "pc", "", pinned()),
        policy("app", "pc", r"C:\data", keep_latest(1)),
    ];
    assert_eq!(
        retention_pin_targets(&defined, &windows),
        [r"app@pc:C:\data"]
    );
}

fn exported() -> BTreeMap<String, serde_json::Value> {
    ["(global)", "app@ns", "app@ns:/pvc/a", "db@ns:/pvc/a"]
        .into_iter()
        .map(|k| (k.to_string(), serde_json::json!({ "from": k })))
        .collect()
}

fn copied(mode: PolicyCopyModeSpec, scope: PolicyCopyScope) -> Vec<String> {
    let defined = [
        global(),
        policy("app", "ns", "/pvc/a", PolicyRetention::default()),
    ];
    let ids = selected(&[("app", "ns", "/pvc/a"), ("db", "ns", "/pvc/a")]);
    policies_to_copy(exported(), &defined, mode, scope, &ids)
        .into_keys()
        .collect()
}

/// The same policies `snapshot migrate --policies` would have copied.
#[test]
fn copy_modes_match_what_kopia_migrates() {
    use PolicyCopyModeSpec::{Copy, CopyOverwrite, None};
    use PolicyCopyScope::{AllPolicies, SelectedIdentities};
    for scope in [AllPolicies, SelectedIdentities] {
        assert!(copied(None, scope).is_empty());
    }
    assert_eq!(copied(Copy, AllPolicies), ["app@ns", "db@ns:/pvc/a"]);
    assert_eq!(copied(Copy, SelectedIdentities), ["db@ns:/pvc/a"]);
    assert_eq!(copied(CopyOverwrite, AllPolicies).len(), 4);
    assert_eq!(
        copied(CopyOverwrite, SelectedIdentities),
        ["app@ns:/pvc/a", "db@ns:/pvc/a"]
    );
}
