//! The policies a destination needs before a migrate (#935): what is copied,
//! and which targets get the retention pin.

use super::*;
use crate::workspec::{KOPIA_KEEP_MAX, PolicyCopyModeSpec};
use kopiur_kopia::MigrateSources;
use kopiur_kopia::{PolicyEntry, PolicyRetention, SnapshotSource};

fn policy(user: &str, host: &str, path: &str, retention: PolicyRetention) -> PolicyEntry {
    PolicyEntry {
        target: SnapshotSource {
            host: host.into(),
            user_name: user.into(),
            path: path.into(),
        },
        retention,
        no_parent: false,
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

fn pin_targets(defined: &[PolicyEntry], ids: &BTreeSet<IdentityTriple>) -> Vec<String> {
    plan_pins(defined, ids).targets.into_iter().collect()
}

/// The reported setup: only the default global policy, so nothing protects the
/// copies. Every selected path gets its own pin, and nothing else does.
#[test]
fn each_unpinned_identity_is_pinned_at_its_own_path() {
    let ids = selected(&[("app", "ns", "/pvc/a"), ("app", "ns", "/pvc/b")]);
    assert_eq!(
        pin_targets(&[global()], &ids),
        ["app@ns:/pvc/a", "app@ns:/pvc/b"]
    );
}

/// `root@nas:/photos` is someone else's, kept in check by kopia's retention at
/// `root@nas`. Replicating `/docs` must not turn that off.
#[test]
fn another_source_of_the_same_user_keeps_its_retention() {
    let ids = selected(&[("root", "nas", "/docs")]);
    let defined = [global(), policy("root", "nas", "", keep_latest(7))];
    assert_eq!(pin_targets(&defined, &ids), ["root@nas:/docs"]);
}

#[test]
fn an_identity_pinned_at_its_path_or_by_a_backup_is_left_alone() {
    let ids = selected(&[("app", "ns", "/pvc/a")]);
    let at_path = [
        global(),
        policy("app", "ns", "", keep_latest(3)),
        policy("app", "ns", "/pvc/a", pinned()),
    ];
    assert!(pin_targets(&at_path, &ids).is_empty());
    let by_backup = [
        global(),
        policy("app", "ns", "", pinned()),
        // The policy a backup writes at its path carries no keep value.
        policy("app", "ns", "/pvc/a", PolicyRetention::default()),
    ];
    assert!(pin_targets(&by_backup, &ids).is_empty());
}

#[test]
fn a_partial_pin_is_not_a_pin() {
    let ids = selected(&[("app", "ns", "/pvc/a")]);
    let mut partial = pinned();
    partial.keep_annual = None;
    for retention in [partial, keep_latest(5), PolicyRetention::default()] {
        for scope in ["", "/pvc/a"] {
            let defined = [policy("app", "ns", scope, retention)];
            assert_eq!(pin_targets(&defined, &ids), ["app@ns:/pvc/a"]);
        }
    }
}

/// kopia may hold two manifests for one target; either could win.
#[test]
fn every_duplicate_manifest_must_be_pinned() {
    let ids = selected(&[("app", "ns", "/pvc/a")]);
    for scope in ["", "/pvc/a"] {
        let defined = [
            policy("app", "ns", scope, pinned()),
            policy("app", "ns", scope, keep_latest(3)),
        ];
        assert_eq!(pin_targets(&defined, &ids), ["app@ns:/pvc/a"]);
    }
}

/// The six values can come from different scopes, each from the most specific one
/// that sets it, down to a global policy someone pinned by hand.
#[test]
fn retention_is_judged_as_kopia_merges_it() {
    let ids = selected(&[("app", "ns", "/pvc/a")]);
    let max = Some(KOPIA_KEEP_MAX);
    let latest = PolicyRetention {
        keep_latest: max,
        ..Default::default()
    };
    let rest = PolicyRetention {
        keep_latest: Some(3),
        ..pinned()
    };
    let split = [
        policy("app", "ns", "/pvc", latest),
        policy("app", "ns", "", rest),
        global(),
    ];
    assert!(plan_pins(&split, &ids).is_empty());
    for (user, host) in [("", ""), ("", "ns")] {
        assert!(plan_pins(&[policy(user, host, "", pinned())], &ids).is_empty());
    }
}

/// A policy between `user@host` and the path wins over the backup's pin.
#[test]
fn a_more_specific_policy_reopens_a_backup_pin() {
    let ids = selected(&[("app", "ns", "/pvc/a")]);
    let needs_pin =
        |p: PolicyEntry| !plan_pins(&[policy("app", "ns", "", pinned()), p], &ids).is_empty();
    for covering in ["/", "/pvc", "/pvc/a"] {
        assert!(needs_pin(policy("app", "ns", covering, keep_latest(1))));
        let mut orphan = policy("app", "ns", covering, PolicyRetention::default());
        orphan.no_parent = true;
        assert!(needs_pin(orphan), "noParent at {covering}");
    }
    for (user, host, path) in [
        ("app", "ns", "/pvc/ab"),
        ("app", "ns", "/pvc/a/child"),
        ("other", "ns", "/pvc/a"),
        ("app", "elsewhere", "/pvc/a"),
        ("", "ns", ""),
    ] {
        assert!(!needs_pin(policy(user, host, path, keep_latest(1))));
    }
    let windows = selected(&[("app", "pc", r"C:\data\x")]);
    for covering in [r"C:\", r"C:\data"] {
        let defined = [
            policy("app", "pc", "", pinned()),
            policy("app", "pc", covering, keep_latest(1)),
        ];
        assert_eq!(pin_targets(&defined, &windows), [r"app@pc:C:\data\x"]);
    }
}

/// kopia reads a target from one string, and stores a misread one without an
/// error. These need a wider target, or none exists.
#[test]
fn an_identity_kopia_cannot_name_gets_the_next_wider_target() {
    for (user, host, path, target) in [
        ("app", "ns", "/", Some("app@ns:/")),
        ("app", "ns", "/data/", Some("app@ns")),
        ("app", "", "/data", Some("app@:/data")),
        ("jon@example.com", "h", "/p", Some("@h")),
        ("DOM:jon", "h", "/p", Some("@h")),
        ("", "h", "/p", Some("@h")),
        ("app", "fe80::1", "/p", None),
        ("", "", "/p", None),
    ] {
        let plan = plan_pins(&[], &selected(&[(user, host, path)]));
        let exact = format!("{user}@{host}:{path}");
        let targets: Vec<_> = plan.targets.iter().map(String::as_str).collect();
        assert_eq!(targets, target.into_iter().collect::<Vec<_>>(), "{exact}");
        assert_eq!(plan.unreachable.len(), usize::from(target.is_none()));
        assert!(!plan.is_empty(), "{exact}: a run must not go on in silence");
        let widened = target.is_some_and(|t| t != exact);
        assert_eq!(plan.widened.len(), usize::from(widened), "{exact}");
    }
}

/// kopia's parent of `/data/` is `/`: a policy at `/data` does not apply there,
/// so it must not make every run write the pin again.
#[test]
fn a_wider_pin_is_recognised_on_the_next_run() {
    let ids = selected(&[("app", "ns", "/data/"), ("jon@example.com", "h", "/p")]);
    let after = [
        global(),
        policy("app", "ns", "", pinned()),
        policy("app", "ns", "/data", keep_latest(3)),
        policy("", "h", "", pinned()),
    ];
    assert!(plan_pins(&after, &ids).is_empty());
}

type Policies = BTreeMap<String, serde_json::Value>;

/// A policy the way kopia prints it: every section is there, unset ones empty.
fn body(ignore: &str, keep_latest: Option<i64>) -> serde_json::Value {
    let mut b = serde_json::json!({
        "retention": {}, "files": {}, "upload": {}, "logging": { "directories": {} },
    });
    if !ignore.is_empty() {
        b["files"]["ignore"] = serde_json::json!([ignore]);
    }
    if let Some(n) = keep_latest {
        b["retention"]["keepLatest"] = n.into();
    }
    b
}

fn exported() -> Policies {
    ["(global)", "app@ns", "app@ns:/pvc/a", "db@ns:/pvc/a"]
        .into_iter()
        .map(|k| (k.to_string(), body("from-source", Some(2))))
        .collect()
}

fn copied(dest: &Policies, mode: PolicyCopyModeSpec, scope: PolicyCopyScope) -> Policies {
    let ids = selected(&[("app", "ns", "/pvc/a"), ("db", "ns", "/pvc/a")]);
    policies_to_copy(exported(), dest, mode, scope, &ids)
}

/// The same targets `snapshot migrate --policies` would have copied.
#[test]
fn copy_modes_cover_what_kopia_migrates() {
    use PolicyCopyModeSpec::{Copy, CopyOverwrite, None as NoCopy};
    use PolicyCopyScope::{AllPolicies, SelectedIdentities};
    let dest = Policies::from([
        ("(global)".to_string(), body("dest", Some(10))),
        ("app@ns:/pvc/a".to_string(), body("dest", None)),
    ]);
    let targets = |mode, scope| copied(&dest, mode, scope).into_keys().collect::<Vec<_>>();
    for scope in [AllPolicies, SelectedIdentities] {
        assert!(targets(NoCopy, scope).is_empty());
    }
    assert_eq!(targets(Copy, AllPolicies), ["app@ns", "db@ns:/pvc/a"]);
    assert_eq!(targets(Copy, SelectedIdentities), ["db@ns:/pvc/a"]);
    assert_eq!(targets(CopyOverwrite, AllPolicies).len(), 4);
    assert_eq!(
        targets(CopyOverwrite, SelectedIdentities),
        ["app@ns:/pvc/a", "db@ns:/pvc/a"]
    );
}

/// The import itself must never lower a pin: a run that dies right after it
/// would leave the copies unprotected.
#[test]
fn copied_policies_keep_the_destinations_retention() {
    let dest = Policies::from([
        ("(global)".to_string(), body("dest", Some(10))),
        ("app@ns:/pvc/a".to_string(), body("", Some(KOPIA_KEEP_MAX))),
    ]);
    let out = copied(
        &dest,
        PolicyCopyModeSpec::CopyOverwrite,
        PolicyCopyScope::AllPolicies,
    );
    let source = |keep| body("from-source", keep);
    assert_eq!(out["(global)"], source(Some(10)));
    assert_eq!(out["app@ns:/pvc/a"], source(Some(KOPIA_KEEP_MAX)));
    assert_eq!(out["app@ns"], source(None), "none there, none copied");
    assert_eq!(out["db@ns:/pvc/a"], source(None));

    // The next run finds exactly that and writes nothing.
    let again = copied(
        &out,
        PolicyCopyModeSpec::CopyOverwrite,
        PolicyCopyScope::AllPolicies,
    );
    assert!(again.is_empty(), "{again:?}");
}

/// Switching from `none` to `copy`: the pins Kopiur wrote are not a policy of
/// the destination's own.
#[test]
fn copy_does_not_mistake_a_pin_for_an_existing_policy() {
    let dest = Policies::from([
        ("app@ns:/pvc/a".to_string(), body("", Some(KOPIA_KEEP_MAX))),
        (
            "db@ns:/pvc/a".to_string(),
            body("dest", Some(KOPIA_KEEP_MAX)),
        ),
    ]);
    let out = copied(
        &dest,
        PolicyCopyModeSpec::Copy,
        PolicyCopyScope::SelectedIdentities,
    );
    assert_eq!(
        out,
        Policies::from([(
            "app@ns:/pvc/a".to_string(),
            body("from-source", Some(KOPIA_KEEP_MAX))
        )])
    );
}

/// One policy kopia refuses makes it reject the whole import, and one it
/// misreads lands on another target.
#[test]
fn only_policies_kopia_imports_as_written_are_copied() {
    use crate::replicate::retention_pin::imports_as_written;
    for ok in [
        "(global)",
        "@ns",
        "app@ns",
        "app@ns:/",
        "app@ns:/pvc/a",
        r"app@pc:C:\data",
        r"app@pc:C:\",
    ] {
        assert!(imports_as_written(ok), "{ok}");
    }
    for refused in [
        "app@ns:/pvc/a/",
        r"app@pc:C:\data\",
        "jon@example.com@h:/p",
        "jon@example.com@h",
        "@ns:/pvc/a",
        "app@fe80::1:/p",
        "app@",
        "app",
    ] {
        assert!(!imports_as_written(refused), "{refused}");
    }
}

/// With `--all` kopia lists the source again, and copies an identity that appeared since
/// the run pinned the ones it knew of.
#[test]
fn a_migrate_names_exactly_the_identities_that_were_pinned() {
    let two = BTreeSet::from([t("app", "ns", "/pvc/a"), t("app", "ns", "/pvc/b")]);
    assert_eq!(
        sources_to_migrate(&two),
        MigrateSources::List(vec!["app@ns:/pvc/a".into(), "app@ns:/pvc/b".into()])
    );

    // kopia would read these as another source, and copy nothing for them.
    for odd in [
        t("jon@example.com", "laptop", "/home"),
        t("app", "ns:1", "/data"),
        t("app", "ns", "/data/"),
        t("app", "ns", "relative"),
        t("", "ns", "/data"),
    ] {
        let mut with_odd = two.clone();
        with_odd.insert(odd.clone());
        assert_eq!(
            sources_to_migrate(&with_odd),
            MigrateSources::All,
            "{odd:?}"
        );
    }
    // `--sources` needs a value, and a command line has a limit.
    assert_eq!(sources_to_migrate(&BTreeSet::new()), MigrateSources::All);
    let many = (0..40_000).map(|i| t("app", "ns", &format!("/a/path/of/some/length/{i}")));
    assert_eq!(sources_to_migrate(&many.collect()), MigrateSources::All);
}
