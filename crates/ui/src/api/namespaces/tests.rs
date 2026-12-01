use super::*;

fn ns(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).to_string()).collect()
}

#[test]
fn tally_counts_per_namespace_sorted_by_name() {
    let got = tally(ns(&["media", "kopiur-dev", "media", "billing", "media"]));
    assert_eq!(
        got,
        vec![
            NamespaceSummary {
                name: "billing".into(),
                objects: 1
            },
            NamespaceSummary {
                name: "kopiur-dev".into(),
                objects: 1
            },
            NamespaceSummary {
                name: "media".into(),
                objects: 3
            },
        ]
    );
}

/// A caller permitted nowhere sees nothing — an empty list, not an error,
/// so the switcher still offers "all namespaces".
#[test]
fn nothing_visible_is_an_empty_list() {
    assert!(tally(Vec::<String>::new()).is_empty());
}

/// An object with no namespace (a cluster-scoped kind leaking in) is not a
/// namespace called "".
#[test]
fn an_empty_namespace_is_not_counted() {
    assert_eq!(
        tally(ns(&["", "media"])),
        vec![NamespaceSummary {
            name: "media".into(),
            objects: 1
        }]
    );
}
