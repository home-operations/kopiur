//! Adoption behind a kopia server login, where rows of every policy carry the
//! login's user and host.

use super::*;
use crate::test_fixtures::{direct_repo, server_repo, server_repo_as};

fn plan(
    policy: &PolicyIdentity,
    cluster: Option<&str>,
    rows: Vec<AdoptionCandidate>,
) -> AdoptionPlan {
    plan_adoption(
        SnapshotAdoption::Adopt,
        policy,
        cluster,
        rows,
        &AdoptionHistory {
            own_snapshot_ids: &BTreeSet::new(),
            has_history: false,
            scan_requested_identity: None,
        },
        &delete_gate(),
    )
}

fn adopted(plan: &AdoptionPlan) -> Vec<&str> {
    plan.adopt.iter().map(|c| c.snapshot_id.as_str()).collect()
}

fn login(id: &ResolvedIdentity) -> PolicyIdentity {
    PolicyIdentity::new(&server_repo("Login").route().unwrap(), id).unwrap()
}

#[test]
fn only_the_policys_own_rows_are_adopted() {
    let row = |id: &str, user: &str, host: &str, path: &str| {
        candidate(id, identity(user, host, Some(path)), false)
    };
    let rows = vec![
        row("ours", "kopiur", "cluster-a", "/billing/pg/pvc/data"),
        row("sibling", "kopiur", "cluster-a", "/billing/redis/pvc/data"),
        row("elsewhere", "kopiur", "cluster-a", "/payments/pg/pvc/data"),
        // What the policy calls itself is another user's name on this server.
        row("same-name", "pg", "billing", "/pvc/data"),
        row("stranger", "alice", "laptop", "/billing/pg/pvc/data"),
    ];
    let plan = plan(
        &login(&identity("pg", "billing", Some("/pvc/data"))),
        None,
        rows,
    );
    assert_eq!(adopted(&plan), ["ours"]);
    assert_eq!((plan.identity_matched, plan.unmatched), (1, 4));
}

/// A login host with a dot looks like `<namespace>.<cluster>`, but names neither.
#[test]
fn the_cluster_is_read_from_the_policy_not_from_the_login() {
    let route = server_repo_as("nas.local", "Login").route().unwrap();
    for (host, wanted) in [
        ("billing.east", vec!["row"]),
        // An explicit hostname naming another cluster stays refused.
        ("billing.west", vec![]),
    ] {
        let policy = PolicyIdentity::new(&route, &identity("pg", host, Some("/pvc/data"))).unwrap();
        let path = format!("/{host}/pg/pvc/data");
        let row = candidate("row", identity("kopiur", "nas.local", Some(&path)), false);
        assert_eq!(
            adopted(&plan(&policy, Some("east"), vec![row])),
            wanted,
            "{host}"
        );
    }
}

/// A selector policy has no path of its own, so it matches no row, not even one
/// without a path.
#[test]
fn a_policy_without_a_path_adopts_nothing() {
    for repo in [
        direct_repo(),
        server_repo("PerPolicy"),
        server_repo("Login"),
    ] {
        let policy =
            PolicyIdentity::new(&repo.route().unwrap(), &identity("fleet", "apps", None)).unwrap();
        assert_eq!(policy.label(), "fleet@apps");
        let rows = vec![
            candidate("a", identity("fleet", "apps", None), false),
            candidate("b", identity("fleet", "apps", Some("/pvc/x")), false),
            candidate("c", identity("kopiur", "cluster-a", None), false),
        ];
        assert!(plan(&policy, None, rows).adopt.is_empty());
    }
}

/// Status and events name what kopia recorded, and a changed mode asks for a new
/// scan.
#[test]
fn the_label_is_the_recorded_name() {
    let id = identity("pg", "billing", Some("/pvc/data"));
    assert_eq!(on_direct(&id).label(), "pg@billing:/pvc/data");
    assert_eq!(login(&id).label(), "kopiur@cluster-a:/billing/pg/pvc/data");
}
