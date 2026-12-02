use super::*;

// --- classify_hostname (M1) ---

#[test]
fn classify_hostname_table() {
    let cases: &[(&str, Option<&str>, HostClass<'_>)] = &[
        // No cluster identity configured at all: always Bare, dot or no dot.
        (
            "billing",
            None,
            HostClass::Bare {
                namespace: "billing",
            },
        ),
        (
            "billing.east",
            None,
            HostClass::Bare {
                namespace: "billing.east",
            },
        ),
        // Empty cluster string behaves like None (defensive; shouldn't occur post
        // admission-validation, but classify_hostname is total).
        (
            "billing",
            Some(""),
            HostClass::Bare {
                namespace: "billing",
            },
        ),
        // No dot in the hostname at all.
        (
            "billing",
            Some("east"),
            HostClass::Bare {
                namespace: "billing",
            },
        ),
        // Exact suffix match => ours.
        (
            "ns.east",
            Some("east"),
            HostClass::OwnCluster { namespace: "ns" },
        ),
        // Different suffix => another cluster's.
        (
            "ns.west",
            Some("east"),
            HostClass::ForeignCluster { suffix: "west" },
        ),
        // Only an EXACT suffix match is "own" — "east.x" != "east".
        (
            "ns.east.x",
            Some("east"),
            HostClass::ForeignCluster { suffix: "east.x" },
        ),
        // Empty namespace part or empty suffix: Bare, whole hostname verbatim.
        (
            ".east",
            Some("east"),
            HostClass::Bare { namespace: ".east" },
        ),
        ("ns.", Some("east"), HostClass::Bare { namespace: "ns." }),
        // Case-sensitive suffix comparison.
        (
            "ns.East",
            Some("east"),
            HostClass::ForeignCluster { suffix: "East" },
        ),
        // Hostname exactly equal to the cluster name, no dot => Bare, never
        // OwnCluster (there is no namespace/cluster split to make).
        ("east", Some("east"), HostClass::Bare { namespace: "east" }),
    ];
    for (hostname, cluster, expected) in cases {
        assert_eq!(
            classify_hostname(hostname, *cluster),
            *expected,
            "classify_hostname({hostname:?}, {cluster:?})"
        );
    }
}

#[test]
fn classify_hostname_round_trips_the_rendered_default() {
    // For any valid namespace + cluster, classifying the hostname
    // resolve_identity's own default would render must come back OwnCluster
    // with the original namespace — the write path and the read path agree.
    for (ns, cluster) in [
        ("billing", "east"),
        ("a", "b"),
        ("kube-system", "prod-1"),
        ("default", "us-west-2"),
    ] {
        let rendered = format!("{ns}.{cluster}");
        assert_eq!(
            classify_hostname(&rendered, Some(cluster)),
            HostClass::OwnCluster { namespace: ns },
            "rendered={rendered:?} cluster={cluster:?}"
        );
    }
}
