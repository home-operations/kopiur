use std::collections::HashMap;

use super::*;
use crate::backend::{Backend, BackendRef, KopiaServerBackend};
use crate::common::Encryption;
use crate::identity_string;
use crate::testutil::from_yaml;

pub(super) fn direct() -> RepositoryRoute {
    let backend: Backend = from_yaml("filesystem: { path: /repo }");
    let encryption: Encryption = from_yaml("passwordSecretRef: { name: pw }");
    RepositoryRoute::resolve(backend.split(), Some(&encryption)).unwrap()
}

pub(super) fn server(mode: &str) -> RepositoryRoute {
    let wire: KopiaServerBackend = from_yaml(&format!(
        "{{ url: \"https://kopia:51515\", login: {{ username: kopiur, hostname: cluster-a, \
         passwordSecretRef: {{ name: s }} }}, snapshotIdentity: {mode} }}"
    ));
    RepositoryRoute::resolve(BackendRef::Server(&wire), None).unwrap()
}

pub(super) fn id(username: &str, hostname: &str) -> ResolvedIdentity {
    ResolvedIdentity {
        username: username.into(),
        hostname: hostname.into(),
        source_path: None,
    }
}

fn path(p: &str) -> SourcePath {
    SourcePath::parse(p).unwrap()
}

#[test]
fn per_policy_routes_render_exactly_what_identity_string_does() {
    for (user, host, p) in [
        ("pg", "billing", "/pvc/data"),
        ("a%/b", "ns.east", "relative/x"),
        ("u", "h", "/with space:and colon%2F"),
    ] {
        let mut resolved = id(user, host);
        resolved.source_path = Some(p.to_string());
        for route in [direct(), server("PerPolicy")] {
            let recorded = RecordedIdentity::for_route(&route, &resolved, &path(p)).unwrap();
            assert_eq!(recorded.to_string(), identity_string(&resolved));
            assert_eq!(recorded.username(), user);
            assert_eq!(recorded.hostname(), host);
            assert_eq!(recorded.path(), p);
        }
    }
}

#[test]
fn login_routes_record_the_login_and_keep_the_policy_in_the_path() {
    for (user, host, p, want) in [
        ("pg", "billing", "/pvc/data", "/billing/pg/pvc/data"),
        ("pg", "billing", "pvc/data", "/billing/pg%/pvc/data"),
        ("a/b", "c%d", "/x%2F", "/c%25d/a%2Fb/x%2F"),
        ("pg", "billing", "/", "/billing/pg/"),
        ("pg", "billing", "//x", "/billing/pg//x"),
    ] {
        let recorded =
            RecordedIdentity::for_route(&server("Login"), &id(user, host), &path(p)).unwrap();
        assert_eq!(recorded.to_string(), format!("kopiur@cluster-a:{want}"));
        assert_eq!(
            decode_login_path(recorded.path()),
            Some((host.to_string(), user.to_string(), path(p)))
        );
    }
}

/// `ResolvedIdentity::source_path` is not consulted: the caller passes the path
/// after per-member resolution, and the two may differ.
#[test]
fn the_path_argument_wins() {
    let mut resolved = id("u", "h");
    resolved.source_path = Some("/stale".into());
    let recorded = RecordedIdentity::for_route(&direct(), &resolved, &path("/live")).unwrap();
    assert_eq!(recorded.to_string(), "u@h:/live");
}

/// `pg@h:/a:/b` would otherwise come from two different identities, and kopia
/// would read both as host `h`.
#[test]
fn an_identity_kopia_would_misread_is_refused() {
    let ok = RecordedIdentity::for_route(&direct(), &id("pg", "h"), &path("/a:/b")).unwrap();
    assert_eq!(ok.to_string(), "pg@h:/a:/b");
    for route in [direct(), server("PerPolicy"), server("Login")] {
        for (user, host) in [
            ("pg", "h:/a"),
            ("", "h"),
            ("pg", ""),
            ("a b", "h"),
            ("a@b", "h"),
        ] {
            let got = RecordedIdentity::for_route(&route, &id(user, host), &path("/b"));
            assert!(got.is_err(), "{user:?}@{host:?}: {got:?}");
        }
    }
}

#[test]
fn a_source_path_is_never_empty_and_has_no_control_characters() {
    assert!(SourcePath::parse("").is_err());
    assert!(SourcePath::parse("/a\nb").is_err());
    assert_eq!(path("/a b").as_str(), "/a b");
}

/// Characters that can confuse the encoding: both escaped ones, the digits of
/// both escapes, a lowercase twin, and an ordinary letter.
const ALPHABET: [char; 7] = ['/', '%', '2', '5', 'F', 'f', 'a'];

/// Every non-empty string over [`ALPHABET`] of at most `max` characters.
fn strings(max: usize) -> Vec<String> {
    let mut all = Vec::new();
    let mut last = vec![String::new()];
    for _ in 0..max {
        last = last
            .iter()
            .flat_map(|s| ALPHABET.iter().map(move |c| format!("{s}{c}")))
            .collect();
        all.extend(last.iter().cloned());
    }
    all
}

#[test]
fn the_encoding_is_injective_and_round_trips() {
    let names = strings(2);
    let paths: Vec<_> = strings(2).iter().map(|p| path(p)).collect();
    let mut seen = HashMap::new();
    for host in &names {
        for user in &names {
            for p in &paths {
                let encoded = encode_login_path(host, user, p);
                assert_eq!(
                    decode_login_path(&encoded),
                    Some((host.clone(), user.clone(), p.clone())),
                    "{encoded}"
                );
                if let Some(other) = seen.insert(encoded.clone(), (host, user, p)) {
                    panic!("{encoded}: {other:?} and {:?}", (host, user, p));
                }
            }
        }
    }
    assert_eq!(seen.len(), 56 * 56 * 56);
}

/// Names long enough to hold a whole escape sequence, which two characters
/// cannot.
#[test]
fn names_that_look_already_encoded_round_trip() {
    let mut seen = HashMap::new();
    for name in strings(4) {
        for p in ["/x", "x"] {
            let as_host = encode_login_path(&name, "u", &path(p));
            let as_user = encode_login_path("h", &name, &path(p));
            for (encoded, host, user) in [(as_host, &*name, "u"), (as_user, "h", &*name)] {
                assert_eq!(
                    decode_login_path(&encoded),
                    Some((host.to_string(), user.to_string(), path(p)))
                );
                assert_eq!(seen.insert(encoded.clone(), ()), None, "{encoded}");
            }
        }
    }
}

/// Whatever decodes re-encodes to the same bytes, so nothing is accepted that
/// the encoder could not have written.
#[test]
fn decode_accepts_only_what_encode_writes() {
    let mut accepted = 0;
    for tail in strings(6) {
        let candidate = format!("/{tail}");
        if let Some((host, user, p)) = decode_login_path(&candidate) {
            assert_eq!(encode_login_path(&host, &user, &p), candidate);
            accepted += 1;
        }
    }
    assert!(accepted > 1000, "{accepted}");
}

#[test]
fn foreign_paths_do_not_decode() {
    for raw in [
        "",
        "/",
        "relative/u/x",
        "/host",
        "/host/user",        // no source path
        "//user/x",          // empty hostname
        "/host//x",          // empty username
        "/host/%/x",         // empty username, relative
        "/host/user%/",      // empty relative path
        "/host/user%//x",    // absolute path marked relative
        "/ho%st/user/x",     // bare percent
        "/host/us%2fer/x",   // lowercase escape
        "/host/us%41er/x",   // escape the encoder never writes
        "/host/user%%/x",    // two markers
        "/ho@st/user/x",     // not a legal hostname
        "/host/us er/x",     // not a legal username
        "/host/user/x\u{7}", // not a legal source path
    ] {
        assert_eq!(decode_login_path(raw), None, "{raw:?}");
    }
}
