//! Placement on direct storage, exactly as before a hostname could be read from a
//! path, and the row written for an entry.

use super::*;

/// One placement pass, as text.
fn placed(cluster: Option<&str>, foreign: ForeignSnapshots, placement: &Placement<'_>) -> String {
    let listing = [
        entry("bare", ("u", "billing", "/p"), t(5)),
        entry("own", ("u", "billing.east", "/p"), t(5)),
        entry("west", ("u", "billing.west", "/p"), t(5)),
        entry("ghost", ("u", "ghost", "/p"), t(5)),
        // Shaped like a login's path, which means nothing here.
        entry("shaped", ("alice", "laptop", "/billing/pg/pvc/data"), t(5)),
    ];
    let rows = [id_row("r", "old", ("u", "gone.west", "/p"), Some(t(9)))];
    let allowed = candidates(&listing, &rows, cluster)
        .into_iter()
        .map(|ns| (ns.clone(), ns == "billing"))
        .collect::<BTreeMap<_, _>>();
    let pass = run_pass(&listing, &rows, cluster, foreign, placement, &allowed);
    let decisions = decisions_by_name(&pass);
    format!(
        "asked={:?} {decisions:?} ignored={:?} count={} by={:?} rows={:?}",
        allowed.keys().collect::<Vec<_>>(),
        pass.foreign_ignored_ids,
        pass.foreign_count,
        pass.foreign_suffix_counts,
        pass.row_foreign_ignored_ids
    )
}

const GOLDEN: [&str; 6] = [
    r#"asked=["billing", "billing.east", "billing.west", "ghost", "gone.west", "laptop"] [("billing", Place("billing")), ("billing.east", Place("spare")), ("billing.west", Place("spare")), ("ghost", Place("spare")), ("laptop", Place("spare"))] ignored={} count=0 by={} rows={}"#,
    r#"asked=["billing", "ghost", "laptop"] [("billing", Place("billing")), ("billing.east", Place("billing")), ("billing.west", ForeignIgnored), ("ghost", ForeignIgnored), ("laptop", ForeignIgnored)] ignored={"ghost", "shaped", "west"} count=3 by={"ghost": 1, "laptop": 1, "west": 1} rows={"old"}"#,
    r#"asked=["billing", "ghost", "laptop"] [("billing", Place("billing")), ("billing.east", Place("billing")), ("billing.west", Place("spare")), ("ghost", Place("spare")), ("laptop", Place("spare"))] ignored={} count=1 by={"west": 1} rows={}"#,
    r#"asked=["billing", "billing.east", "billing.west", "ghost", "gone.west", "laptop"] [("billing", Place("media")), ("billing.east", Place("media")), ("billing.west", Place("media")), ("ghost", Place("media")), ("laptop", Place("media"))] ignored={} count=0 by={} rows={}"#,
    r#"asked=["billing", "ghost", "laptop"] [("billing", Place("media")), ("billing.east", Place("media")), ("billing.west", ForeignIgnored), ("ghost", Place("media")), ("laptop", Place("media"))] ignored={"west"} count=1 by={"west": 1} rows={"old"}"#,
    r#"asked=["billing", "ghost", "laptop"] [("billing", Place("media")), ("billing.east", Place("media")), ("billing.west", ForeignIgnored), ("ghost", Place("media")), ("laptop", Place("media"))] ignored={"west"} count=1 by={"west": 1} rows={"old"}"#,
];

#[test]
fn placement_on_direct_storage_is_unchanged() {
    let allowed = AllowedNamespaces::List(vec!["billing".into()]);
    let cluster_wide = Placement::Cluster {
        allowed: &allowed,
        fallback: Some("spare"),
    };
    let own = Placement::Namespace("media");
    let runs = [
        (None, ForeignSnapshots::Ignore, &cluster_wide),
        (Some("east"), ForeignSnapshots::Ignore, &cluster_wide),
        (Some("east"), ForeignSnapshots::Fallback, &cluster_wide),
        (None, ForeignSnapshots::Ignore, &own),
        (Some("east"), ForeignSnapshots::Ignore, &own),
        (Some("east"), ForeignSnapshots::Fallback, &own),
    ];
    for ((cluster, foreign, placement), golden) in runs.into_iter().zip(GOLDEN) {
        assert_eq!(placed(cluster, foreign, placement), golden);
    }
}
