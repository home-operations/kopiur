use super::*;

// --- the human roles --------------------------------------------------------

/// The viewer's exact rule set. Asserted whole: a subset assertion cannot fail
/// when someone widens a grant, which is the only direction that matters here.
#[test]
fn viewer_role_is_exactly_read_only() {
    let expected = vec![
        (
            strs(&["kopiur.home-operations.com"]),
            strs(ALL_CRDS),
            strs(&["get", "list", "watch"]),
            vec![],
        ),
        (
            strs(&["apiextensions.k8s.io"]),
            strs(&["customresourcedefinitions"]),
            strs(&["get", "list"]),
            vec![],
        ),
        (
            strs(&["events.k8s.io"]),
            strs(&["events"]),
            strs(&["list"]),
            vec![],
        ),
    ];
    assert_eq!(
        shapes(&ui_viewer_rules()),
        expected.into_iter().collect::<BTreeSet<_>>(),
        "the viewer role's rule set must be exactly this"
    );
}

/// The editor's exact verb table. Every entry here is a button in the UI; an
/// entry that is NOT here is a button the UI does not have, and granting it
/// would hand a human more than the console can even ask for.
#[test]
fn editor_role_verb_table_is_exact() {
    let expected = vec![
        (
            strs(&["kopiur.home-operations.com"]),
            strs(&["snapshots"]),
            strs(&["create", "delete"]),
            vec![],
        ),
        (
            strs(&["kopiur.home-operations.com"]),
            strs(&["restores"]),
            strs(&["create"]),
            vec![],
        ),
        (
            strs(&["kopiur.home-operations.com"]),
            strs(PATCHED_CRDS),
            strs(&["patch"]),
            vec![],
        ),
        (
            strs(&[""]),
            strs(&["persistentvolumeclaims"]),
            strs(&["list"]),
            vec![],
        ),
    ];
    assert_eq!(
        shapes(&ui_editor_rules()),
        expected.into_iter().collect::<BTreeSet<_>>(),
        "the editor role's rule set must be exactly this"
    );

    // The absences an exact-set assertion already implies, spelled out because
    // they are the ones a reviewer would look for.
    let rules = ui_editor_rules();
    assert!(!mentions(&rules, "", "secrets"));
    assert!(!mentions(&rules, "", "pods/exec"));
    assert!(!mentions(&rules, "apps", "deployments"));
}

/// Browse is the role that grants `pods/exec` in a namespace, and a session pod
/// loads its repository credentials from its own environment — so anyone who can
/// exec into that namespace can print them. It is therefore shipped UNaggregated
/// and bound deliberately, never folded into the everyday user role.
#[test]
fn browse_role_carries_exec_and_drops_the_deployment_lookup() {
    let rules = ui_browse_rules();
    assert!(
        grants(&rules, "", "pods/exec", "create"),
        "browse is exec: without it the data plane cannot read a file"
    );
    assert!(
        !mentions(&rules, "apps", "deployments"),
        "the UI passes the mover image through KOPIUR_MOVER_IMAGE, so a browsing user must \
         not need (or get) a cluster-wide Deployment read"
    );
    assert!(
        !mentions(&rules, "", "secrets"),
        "the session pod loads the credentials; the browsing user never reads them directly"
    );
    // The session lifecycle it does need.
    for verb in ["create", "get", "list", "delete"] {
        assert!(
            grants(&rules, "batch", "jobs", verb),
            "browse needs {verb} on jobs"
        );
    }
    assert!(grants(&rules, "", "pods/log", "get"));
}

/// Doctor's `ControllerRunning` check reads the controller Deployment. That is
/// the ONLY reason any UI role touches `apps`, and it is confined to a
/// namespaced Role in the operator's namespace rather than a cluster-wide read.
#[test]
fn doctor_role_is_a_namespaced_deployment_read_and_nothing_else() {
    let expected = vec![(
        strs(&["apps"]),
        strs(&["deployments"]),
        strs(&["get", "list"]),
        vec![],
    )];
    assert_eq!(
        shapes(&ui_doctor_role_rules()),
        expected.into_iter().collect::<BTreeSet<_>>(),
        "the doctor Role must grant exactly apps/deployments get,list"
    );
}
