//! What a policy adopts from direct storage, exactly as before snapshots could be
//! recorded under another name.

use super::*;

#[test]
fn adoption_on_direct_storage_is_unchanged() {
    let own = identity("pg", "billing.east", Some("/pvc/data"));
    let rows = || {
        [
            ("same", own.clone()),
            ("user", identity("redis", "billing.east", Some("/pvc/data"))),
            ("host", identity("pg", "billing", Some("/pvc/data"))),
            ("path", identity("pg", "billing.east", Some("/pvc/logs"))),
            ("blank", identity("pg", "billing.east", Some(""))),
            ("pathless", identity("pg", "billing.east", None)),
        ]
        .map(|(id, ident)| candidate(id, ident, false))
        .to_vec()
    };
    let pathless = identity("pg", "billing.east", None);
    let label = "pg@billing.east:/pvc/data";
    let mut got = String::new();
    for (policy, cluster, requested) in [
        (&own, None, None),
        (&own, Some("east"), None),
        (&own, Some("west"), None),
        (&own, Some("west"), Some(label)),
        (&own, Some("west"), Some("pg@billing.east")),
    ] {
        let plan = adopt_plan(policy, cluster, rows(), &BTreeSet::new(), false, requested);
        let ids: Vec<_> = plan.adopt.iter().map(|c| &c.snapshot_id).collect();
        got += &format!(
            "{ids:?} scan={} matched={} unmatched={}\n",
            plan.request_scan, plan.identity_matched, plan.unmatched
        );
    }
    // A selector policy: no path of its own. Only rows with a path exist in kopia.
    let rows = rows()
        .into_iter()
        .filter(|c| c.identity.source_path.is_some());
    for requested in [None, Some("pg@billing.east")] {
        let plan = adopt_plan(
            &pathless,
            None,
            rows.clone().collect(),
            &BTreeSet::new(),
            false,
            requested,
        );
        got += &format!("{} scan={}\n", plan.adopt.len(), plan.request_scan);
    }
    assert_eq!(
        got,
        "\
[\"same\"] scan=true matched=1 unmatched=5
[\"same\"] scan=true matched=1 unmatched=5
[] scan=true matched=0 unmatched=6
[] scan=false matched=0 unmatched=6
[] scan=true matched=0 unmatched=6
0 scan=true
0 scan=false
"
    );
}
