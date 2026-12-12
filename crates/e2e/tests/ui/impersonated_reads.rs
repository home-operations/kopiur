//! The console reads as the bound user: the fleet view and the doctor checks.

use super::*;

// --- scenario 2: reads, as the person the bindings describe ---------------------

/// What a bound user reads, and what `/me` promises them.
///
/// The capability flags are the interesting half. They are answered by
/// `SubjectAccessReview`s about the *impersonated* user, so they are the console
/// telling us what it believes Kubernetes will allow — and every later scenario
/// then checks Kubernetes actually does. A `/me` that promised more than the
/// bindings grant would be a greyed-out button that should have been enabled, or
/// worse, an enabled one that 403s on click.
#[tokio::test]
#[ignore = "requires the e2e harness (KOPIUR_E2E_UI=1 mise run //crates/e2e:test)"]
async fn console_reads_the_fleet_as_the_bound_user() {
    let Some((_client, ui)) = setup().await else {
        return;
    };
    let editor = Subject::editor();

    // /me, scoped to the namespace the browse RoleBinding covers.
    let me: Me = ui
        .send(UiRequest::get(
            &editor,
            format!("/api/v1/me?namespace={E2E_NAMESPACE}"),
        ))
        .await
        .expect("call /me")
        .expect_status(200)
        .json();
    for (granted, what) in [
        (me.can.create_snapshots, "create Snapshots"),
        (me.can.delete_snapshots, "delete Snapshots"),
        (me.can.create_restores, "create Restores"),
        (me.can.patch_policies, "patch SnapshotPolicies"),
        (me.can.create_session_jobs, "create browse session Jobs"),
        (me.can.exec_sessions, "exec into browse session pods"),
    ] {
        assert!(
            granted,
            "/me?namespace={E2E_NAMESPACE} must report that {} may {what}: it is bound to \
             {} cluster-wide and {} in that namespace. A false here greys out a control the \
             apiserver would in fact allow.",
            kopiur_e2e::ui::EDITOR_USER,
            consts::UI_USER_ROLE,
            consts::UI_BROWSE_ROLE,
        );
    }

    // The graph: the fixture repository, Healthy, with an edge to its policy.
    let graph: RepositoryGraph = ui
        .send(UiRequest::get(&editor, "/api/v1/graph"))
        .await
        .expect("call /graph")
        .expect_status(200)
        .json();
    let repo_node = graph
        .nodes
        .iter()
        .find(|n| n.kind == NodeKind::Repository && n.name == REPO)
        .unwrap_or_else(|| {
            panic!(
                "/graph must contain the fixture Repository {REPO}; it returned nodes {:?}",
                graph.nodes.iter().map(|n| &n.name).collect::<Vec<_>>()
            )
        });
    assert!(
        !repo_node.missing,
        "/graph drew Repository {REPO} as a dangling reference, but the object exists and is \
         Ready — node was {repo_node:?}"
    );
    let policy_node = graph
        .nodes
        .iter()
        .find(|n| n.kind == NodeKind::Policy && n.name == POLICY)
        .unwrap_or_else(|| panic!("/graph must contain the fixture SnapshotPolicy {POLICY}"));
    assert!(
        graph
            .edges
            .iter()
            .any(|e| e.from == policy_node.id && e.to == repo_node.id),
        "/graph must draw an edge from SnapshotPolicy {POLICY} to Repository {REPO} — that \
         edge IS the answer to \"where do these backups go\". Edges were {:?}",
        graph
            .edges
            .iter()
            .map(|e| format!("{}->{}", e.from, e.to))
            .collect::<Vec<_>>()
    );

    // The policy filter must EXCLUDE, not merely include.
    let filtered: Page<SnapshotRow> = ui
        .send(UiRequest::get(
            &editor,
            format!("/api/v1/snapshots?namespace={E2E_NAMESPACE}&policy={POLICY}"),
        ))
        .await
        .expect("call /snapshots?policy=")
        .expect_status(200)
        .json();
    let names: BTreeSet<&str> = filtered.items.iter().map(|r| r.name.as_str()).collect();
    assert!(
        names.contains(SNAPSHOT),
        "/snapshots?policy={POLICY} must include {SNAPSHOT}; it returned {names:?}"
    );
    assert!(
        !names.contains(OTHER_SNAPSHOT),
        "/snapshots?policy={POLICY} returned {OTHER_SNAPSHOT}, which belongs to \
         {OTHER_POLICY}. A filter that does not exclude is a snapshots table showing another \
         policy's rows under this policy's heading. Rows: {names:?}"
    );
    for row in &filtered.items {
        assert_eq!(
            row.policy.as_deref(),
            Some(POLICY),
            "/snapshots?policy={POLICY} returned row {} whose policy is {:?}",
            row.name,
            row.policy
        );
    }
    let snapshot_row = filtered
        .items
        .iter()
        .find(|r| r.name == SNAPSHOT)
        .expect("the fixture snapshot is in the filtered page");
    assert!(
        snapshot_row
            .kopia_snapshot_id
            .as_deref()
            .is_some_and(|id| !id.is_empty()),
        "a Succeeded snapshot row must carry the real kopia manifest ID the mover reported; \
         {SNAPSHOT} carried {:?}",
        snapshot_row.kopia_snapshot_id
    );

    // Both repository CRDs resolve through the SAME `{kindPath}` segment shape the
    // API itself mints into `RepositorySummary.kindPath`.
    for (kind_path, name) in [("repository", REPO), ("cluster-repository", CLUSTER_REPO)] {
        let route = match kind_path {
            "repository" => {
                format!("/api/v1/repositories/{kind_path}/{name}?namespace={E2E_NAMESPACE}")
            }
            _ => format!("/api/v1/repositories/{kind_path}/{name}"),
        };
        let detail: RepositoryDetail = ui
            .send(UiRequest::get(&editor, route))
            .await
            .unwrap_or_else(|e| panic!("call the {kind_path} detail for {name}: {e}"))
            .expect_status(200)
            .json();
        assert_eq!(
            detail.summary.name, name,
            "the {kind_path} detail for {name} answered about {:?} instead",
            detail.summary.name
        );
        assert_eq!(
            detail.summary.kind_path, kind_path,
            "the {kind_path} detail for {name} reported kindPath {:?}; the SPA builds every \
             link from this field, so a wrong value is a dead link on every row",
            detail.summary.kind_path
        );
    }
}

// --- scenario 5: doctor, as a user who cannot read Secrets ---------------------

/// The doctor report, rendered for someone the console impersonates.
///
/// `credentials-present` must be a **Pass that carries `denied: [get secrets]` and
/// a `note`** (issue #798). The human roles grant no `secrets` read, so the console
/// cannot read the credential Secrets. It answers from what the controller
/// recorded instead: both fixture repositories are `Ready`, and their bootstrap
/// mover Job stamped `status.resolvedCredentialVersion` when it connected. A `Fail`
/// would tell every console user their healthy cluster is broken, and so — more
/// quietly — did the `Warn` this used to be, with kube's whole `Status` struct in
/// its message.
///
/// The `denied` entry and the `note` are what keep this honest. A bare `Pass` — no
/// `denied` — would mean the console read a Secret, which it must never be able to
/// do; the first assertion below fails on it.
///
/// Assumes what the harness provides: a fresh cluster running the operator image
/// built from this tree, and only this file's repositories in scope (the `ui`
/// shard). A repository some other scenario left not-`Ready` in this namespace
/// would make the check `NotPermitted` instead.
#[tokio::test]
#[ignore = "requires the e2e harness (KOPIUR_E2E_UI=1 mise run //crates/e2e:test)"]
async fn console_doctor_degrades_the_checks_the_user_may_not_run() {
    let Some((_client, ui)) = setup().await else {
        return;
    };

    let report: DoctorReportView = ui
        .send(UiRequest::get(
            &Subject::editor(),
            format!("/api/v1/doctor?namespace={E2E_NAMESPACE}"),
        ))
        .await
        .expect("call /doctor")
        .expect_status(200)
        .json();

    assert_eq!(
        report.checks.len(),
        kopiur_ops::doctor::DoctorCheck::ALL.len(),
        "the console must render every doctor check, so a reader is never silently shown a \
         partial report. Checks: {:?}",
        report.checks.iter().map(|c| &c.check).collect::<Vec<_>>()
    );

    let creds = report
        .checks
        .iter()
        .find(|c| c.check == "credentials-present")
        .expect("the doctor report must include credentials-present");
    assert!(
        creds.denied.iter().any(|d| {
            d.verb == "get"
                && d.resource == "secrets"
                && d.namespace.as_deref() == Some(E2E_NAMESPACE)
        }),
        "credentials-present must name the refused read as data: `get secrets` in \
         {E2E_NAMESPACE}. An empty `denied` means the console read a Secret, which the human \
         roles must never allow. It reported {:?}, denied {:?}, what {:?}.",
        creds.outcome,
        creds.denied,
        creds.what
    );
    assert_eq!(
        creds.outcome,
        DoctorOutcomeView::Pass,
        "credentials-present must pass for a console user on these fixtures: the Secret read \
         is refused, but both repositories are Ready on a mover connect that recorded \
         `status.resolvedCredentialVersion`. NotPermitted here means the controller did not \
         stamp it. It reported {:?} (what {:?}, note {:?}).",
        creds.outcome,
        creds.what,
        creds.note
    );
    let note = creds
        .note
        .as_deref()
        .expect("a pass over a refused Secret read must say how it got its answer");
    assert!(
        note.contains("not readable by you") && note.contains("the controller connected with"),
        "the note must say the Secret was not read and the controller vouches for it: {note}"
    );
    assert_eq!(creds.what, None, "a pass has no finding");
    for denial in &creds.denied {
        assert!(
            denial.sentence.contains("you may not get secrets") && denial.fix.contains("grant"),
            "each denial must carry its plain sentence and its fix, got {denial:?}"
        );
    }

    // What the issue showed: kube's `Status` struct, and a marker for the SPA to
    // find. Neither may appear anywhere in the report.
    let body = serde_json::to_string(&report).expect("the report serializes");
    for forbidden in ["Status {", "(RBAC)"] {
        assert!(
            !body.contains(forbidden),
            "the doctor report must not contain {forbidden:?}: {body}"
        );
    }

    assert_eq!(
        report.exit_code,
        0,
        "a check the user may not run is not a failure — a console user's restricted RBAC \
         must not report a broken cluster. Failing checks: {:?}",
        report
            .checks
            .iter()
            .filter(|c| c.outcome == DoctorOutcomeView::Fail)
            .map(|c| (&c.check, &c.what))
            .collect::<Vec<_>>()
    );
}
