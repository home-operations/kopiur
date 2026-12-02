use super::*;

fn id(username: &str, hostname: &str, path: Option<&str>) -> ResolvedIdentity {
    ResolvedIdentity {
        username: username.into(),
        hostname: hostname.into(),
        source_path: path.map(str::to_string),
    }
}

fn matcher(
    username: Option<&str>,
    hostname: Option<&str>,
    source_path: Option<&str>,
) -> IdentityMatcher {
    IdentityMatcher {
        username: username.map(str::to_string),
        hostname: hostname.map(str::to_string),
        source_path: source_path.map(str::to_string),
    }
}

#[test]
fn empty_include_selects_every_identity() {
    let ids = [
        id("pg", "billing", Some("/pvc/data")),
        id("redis", "cache", Some("/pvc/redis")),
    ];
    assert_eq!(
        replication_identity_overlap(&[], &[], &ids),
        vec![
            "pg@billing:/pvc/data".to_string(),
            "redis@cache:/pvc/redis".to_string(),
        ],
    );
}

#[test]
fn include_glob_narrows_and_all_set_components_must_match() {
    let ids = [
        id("pg-main", "billing", Some("/pvc/data")),
        id("pg-replica", "other", Some("/pvc/data")),
        id("redis", "billing", Some("/pvc/redis")),
    ];
    let include = [matcher(Some("pg-*"), Some("billing"), None)];
    assert_eq!(
        replication_identity_overlap(&include, &[], &ids),
        vec!["pg-main@billing:/pvc/data".to_string()],
    );
}

#[test]
fn exclude_wins_over_include() {
    let ids = [
        id("pg", "billing", Some("/pvc/data")),
        id("pg", "staging", Some("/pvc/data")),
    ];
    let include = [matcher(Some("pg"), None, None)];
    let exclude = [matcher(None, Some("staging"), None)];
    assert_eq!(
        replication_identity_overlap(&include, &exclude, &ids),
        vec!["pg@billing:/pvc/data".to_string()],
    );
}

#[test]
fn all_empty_matcher_matches_nothing_in_either_list() {
    let ids = [id("pg", "billing", Some("/pvc/data"))];
    let empty = [matcher(None, None, None)];
    // As an include entry it selects nothing (include non-empty, no match).
    assert!(replication_identity_overlap(&empty, &[], &ids).is_empty());
    // As an exclude entry it excludes nothing.
    assert_eq!(
        replication_identity_overlap(&[], &empty, &ids).len(),
        1,
        "a defensively-inert empty matcher must not exclude the world"
    );
}

#[test]
fn absent_source_path_matches_only_patterns_covering_empty() {
    let ids = [id("cfg", "ns", None)];
    let star = [matcher(None, None, Some("*"))];
    assert_eq!(replication_identity_overlap(&star, &[], &ids).len(), 1);
    let concrete = [matcher(None, None, Some("/pvc/*"))];
    assert!(replication_identity_overlap(&concrete, &[], &ids).is_empty());
}

#[test]
fn result_is_sorted_and_deduplicated() {
    let ids = [
        id("z", "h", Some("/p")),
        id("a", "h", Some("/p")),
        id("a", "h", Some("/p")),
    ];
    assert_eq!(
        replication_identity_overlap(&[], &[], &ids),
        vec!["a@h:/p".to_string(), "z@h:/p".to_string()],
    );
}
