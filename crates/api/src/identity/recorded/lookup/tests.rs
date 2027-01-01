use super::super::tests::{direct, id, server};
use super::*;
use crate::error::ValidationError;

fn with_path(username: &str, hostname: &str, path: &str) -> ResolvedIdentity {
    ResolvedIdentity {
        source_path: Some(path.into()),
        ..id(username, hostname)
    }
}

fn every_route() -> [RepositoryRoute; 3] {
    [direct(), server("PerPolicy"), server("Login")]
}

/// Direct storage and `PerPolicy` look exactly where the policy says.
#[test]
fn a_policy_is_looked_up_under_its_own_name_unless_the_login_records() {
    let policy = with_path("pg", "billing", "/pvc/data");
    for route in [direct(), server("PerPolicy")] {
        let lookup = RecordedLookup::for_policy(&route, &policy).unwrap();
        assert_eq!(
            (lookup.username(), lookup.hostname(), lookup.path()),
            ("pg", "billing", Some("/pvc/data"))
        );
    }
    let lookup = RecordedLookup::for_policy(&server("Login"), &policy).unwrap();
    assert_eq!(
        (lookup.username(), lookup.hostname(), lookup.path()),
        ("kopiur", "cluster-a", Some("/billing/pg/pvc/data"))
    );
}

/// Only direct storage, where such objects may already exist, still accepts a
/// policy without a path.
#[test]
fn a_policy_without_a_path_is_refused_on_a_server() {
    let lookup = RecordedLookup::for_policy(&direct(), &id("pg", "billing")).unwrap();
    assert_eq!(lookup.path(), None);
    for mode in ["PerPolicy", "Login"] {
        let err = RecordedLookup::for_policy(&server(mode), &id("pg", "billing")).unwrap_err();
        assert!(
            matches!(
                err,
                ValidationError::Identity(IdentityError::PolicySourcePathMissing { .. })
            ),
            "{mode}: {err}"
        );
    }
}

/// An invalid name or path is an error, never the unmapped identity.
#[test]
fn a_failed_mapping_is_an_error() {
    for route in every_route() {
        for bad in [
            with_path("p g", "billing", "/pvc/data"),
            with_path("pg", "billing", "/a\nb"),
            with_path("pg", "billing", ""),
        ] {
            assert!(
                RecordedLookup::for_policy(&route, &bad).is_err(),
                "{route:?}: {bad:?}"
            );
        }
    }
}

#[test]
fn any_path_is_refused_where_every_policy_shares_the_name() {
    for route in [direct(), server("PerPolicy")] {
        let lookup = RecordedLookup::any_path(&route, "pg", "billing").unwrap();
        assert!(lookup.matches(&with_path("pg", "billing", "/pvc/a")));
        assert!(lookup.matches(&with_path("pg", "billing", "/pvc/b")));
        assert!(!lookup.matches(&with_path("pg", "payments", "/pvc/a")));
    }
    let err = RecordedLookup::any_path(&server("Login"), "kopiur", "cluster-a").unwrap_err();
    assert!(err.to_string().contains("sourcePath"), "{err}");
}

/// Two policies of one namespace share the recorded user and host in `Login`
/// mode, so only the path tells them apart.
#[test]
fn a_lookup_never_matches_another_policy() {
    for route in every_route() {
        let lookup =
            RecordedLookup::for_policy(&route, &with_path("pg", "billing", "/pvc/data")).unwrap();
        for (other, same) in [
            (with_path("pg", "billing", "/pvc/data"), true),
            (with_path("redis", "billing", "/pvc/data"), false),
            (with_path("pg", "payments", "/pvc/data"), false),
            (with_path("pg", "billing", "/pvc/logs"), false),
        ] {
            let path = SourcePath::parse(other.source_path.as_deref().unwrap()).unwrap();
            let recorded = RecordedIdentity::for_route(&route, &other, &path).unwrap();
            let row = ResolvedIdentity {
                username: recorded.username().into(),
                hostname: recorded.hostname().into(),
                source_path: Some(recorded.path().into()),
            };
            assert_eq!(lookup.matches(&row), same, "{route:?}: {recorded}");
        }
    }
}

/// Why the collision and fork checks may compare policies by their own names: on
/// any one route, two policies are recorded alike exactly when those are equal.
#[test]
fn policies_are_recorded_alike_only_when_they_call_themselves_the_same() {
    let names = ["pg", "billing", "a/b", "a%2Fb", "a", "b"];
    let paths = ["/pvc/data", "pvc/data", "/", "/b/x", "/x"];
    let mut policies = Vec::new();
    for user in names {
        for host in names {
            policies.extend(paths.map(|p| with_path(user, host, p)));
        }
    }
    for route in every_route() {
        let recorded: Vec<_> = policies
            .iter()
            .map(|p| RecordedLookup::for_policy(&route, p).unwrap())
            .collect();
        for (a, ra) in policies.iter().zip(&recorded) {
            for (b, rb) in policies.iter().zip(&recorded) {
                assert_eq!(a == b, ra == rb, "{route:?}: {a:?} {b:?}");
            }
        }
    }
}

#[test]
fn whose_snapshot_it_is_reads_back_what_was_recorded() {
    for route in every_route() {
        for (user, host, path) in [
            ("pg", "billing.east", "/pvc/data"),
            ("a/b", "c%d", "relative/x"),
            ("fleet", "apps", "/stream/dump.sql"),
        ] {
            let policy = with_path(user, host, path);
            let recorded = RecordedLookup::for_policy(&route, &policy).unwrap();
            let row = ResolvedIdentity {
                username: recorded.username().into(),
                hostname: recorded.hostname().into(),
                source_path: recorded.path().map(String::from),
            };
            assert_eq!(policy_identity_of(&route, &row), Some(policy), "{route:?}");
        }
    }
}

/// `/home/alice/docs` has the shape of a login path. Only the login decides.
#[test]
fn another_users_snapshot_is_never_read_as_a_policy() {
    let login = server("Login");
    for foreign in [
        with_path("alice", "laptop", "/home/alice/docs"),
        with_path("kopiur", "laptop", "/billing/pg/pvc/data"),
        with_path("alice", "cluster-a", "/billing/pg/pvc/data"),
        with_path("kopiur", "cluster-a", "/etc"),
        id("kopiur", "cluster-a"),
    ] {
        assert_eq!(policy_identity_of(&login, &foreign), None, "{foreign:?}");
    }
    // Elsewhere nothing is decoded, so nothing can fail to decode.
    for route in [direct(), server("PerPolicy")] {
        for row in [with_path("u", "h", "/etc"), id("u", "h")] {
            assert_eq!(policy_identity_of(&route, &row), Some(row.clone()));
        }
    }
}

#[test]
fn an_already_recorded_identity_is_not_mapped_again() {
    let row = with_path("kopiur", "cluster-a", "/billing/pg/pvc/data");
    let recorded = RecordedIdentity::already_recorded(&row).unwrap();
    assert_eq!(
        recorded.to_string(),
        "kopiur@cluster-a:/billing/pg/pvc/data"
    );
    assert!(RecordedLookup::from(recorded).matches(&row));
    assert_eq!(RecordedIdentity::already_recorded(&id("u", "h")), None);
    assert_eq!(
        RecordedIdentity::already_recorded(&with_path("u", "h", "")),
        None
    );
}

#[test]
fn an_empty_path_as_written_matches_nothing() {
    let blank = with_path("u", "h", "");
    for route in [direct(), server("PerPolicy")] {
        let lookup = RecordedLookup::as_written(&route, &blank).unwrap();
        assert_eq!(lookup.path(), Some(""));
        assert!(!lookup.matches(&with_path("u", "h", "/pvc/data")));
        let absent = RecordedLookup::as_written(&route, &id("u", "h")).unwrap();
        assert!(absent.matches(&with_path("u", "h", "/pvc/data")));
    }
    for unusable in [blank, id("u", "h")] {
        assert!(RecordedLookup::as_written(&server("Login"), &unusable).is_err());
    }
}
