use super::*;

// -- adoption_candidates extraction --------------------------------------

#[test]
fn candidates_extract_matching_rows_and_skip_the_rest() {
    let ident = identity("app", "billing", Some("/data"));
    let mut rows = vec![
        discovered_row("repo-1", "keep", "aaa", ident.clone()),
        // wrong repo uid
        discovered_row("repo-2", "wrong-repo", "bbb", ident.clone()),
    ];
    // Not a discovered row (origin label scheduled).
    let mut scheduled = discovered_row("repo-1", "scheduled", "ccc", ident.clone());
    scheduled
        .metadata
        .labels
        .as_mut()
        .unwrap()
        .insert(ORIGIN_LABEL.to_string(), "scheduled".to_string());
    rows.push(scheduled);
    // Terminating row — skipped.
    let mut terminating = discovered_row("repo-1", "terminating", "ddd", ident.clone());
    terminating.metadata.deletion_timestamp =
        Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        ));
    rows.push(terminating);
    // Missing status.snapshot — skipped.
    let mut no_status = discovered_row("repo-1", "no-status", "eee", ident.clone());
    no_status.status.as_mut().unwrap().snapshot = None;
    rows.push(no_status);

    let got = adoption_candidates("repo-1", &rows);
    assert_eq!(
        got.len(),
        1,
        "only the one matching, live, status-carrying row"
    );
    assert_eq!(got[0].snapshot_id, "aaa");
    assert_eq!(got[0].namespace, "disc-ns");
    assert_eq!(got[0].identity, ident);
}

#[test]
fn candidates_are_install_scope_wide_and_borrow_store_rows() {
    // #382 M3: the reflector-store path replaces an INSTALL-SCOPE-WIDE
    // live LIST, so — unlike the namespaced child populations (C4) — a
    // discovered row in ANY namespace is a candidate; only the two label
    // gates scope the set. The extractor takes borrowed rows (here: refs
    // into Arc-held storage) so full objects are never wholesale-cloned.
    let ident = identity("app", "billing", Some("/data"));
    let mut other_ns = discovered_row("repo-1", "elsewhere", "bbb", ident.clone());
    other_ns.metadata.namespace = Some("another-ns".to_string());
    let arcs: Vec<std::sync::Arc<Snapshot>> = vec![
        std::sync::Arc::new(discovered_row("repo-1", "here", "aaa", ident.clone())),
        std::sync::Arc::new(other_ns),
        std::sync::Arc::new(discovered_row("repo-2", "wrong-repo", "ccc", ident)),
    ];

    let mut got: Vec<(String, String)> =
        adoption_candidates("repo-1", arcs.iter().map(std::sync::Arc::as_ref))
            .into_iter()
            .map(|c| (c.namespace, c.name))
            .collect();
    got.sort();
    assert_eq!(
        got,
        vec![
            ("another-ns".to_string(), "elsewhere".to_string()),
            ("disc-ns".to_string(), "here".to_string()),
        ],
        "both namespaces' discovered rows count; the other repo's never does"
    );
}

#[test]
fn candidates_carry_the_pin_flag() {
    let ident = identity("app", "billing", Some("/data"));
    let mut row = discovered_row("repo-1", "pinned", "aaa", ident);
    row.spec.pin = true;
    let got = adoption_candidates("repo-1", &[row]);
    assert_eq!(got.len(), 1);
    assert!(got[0].pinned, "spec.pin is carried onto the candidate");
}

#[test]
fn candidates_carry_recorded_meta_and_description() {
    // A discovered row whose scan decoded kopiur-meta (+ description) must
    // not lose either through adoption.
    let ident = identity("app", "billing", Some("/data"));
    let mut row = discovered_row("repo-1", "meta", "aaa", ident);
    let status = row.status.as_mut().unwrap();
    status.recorded = Some(kopiur_api::RecordedSnapshotMeta {
        schema: 1,
        src: kopiur_api::RecordedSrc::Inherited,
        uid: Some(1000),
        gid: Some(1000),
        fs_group: Some(1000),
    });
    status.snapshot.as_mut().unwrap().description = Some("from the repo".into());
    let got = adoption_candidates("repo-1", &[row]);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].recorded.as_ref().unwrap().uid, Some(1000));
    assert_eq!(got[0].description.as_deref(), Some("from the repo"));
}
