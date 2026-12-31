//! Captured kopia output, compared with the live binary on every run.
//!
//! Parsers and error classifiers elsewhere are tested against the files in
//! `tests/fixtures/server/`. Comparing them here keeps those files honest: a kopia that
//! rewords an error fails this suite instead of silently invalidating those tests.
//! To accept a reviewed change, run the suite with `KOPIUR_BLESS=1`.

use std::path::PathBuf;

use serde_json::Value;

use crate::fixture::{KopiaServer, path_str};

/// Stand-ins for what differs between runs. Shaped like the real thing, so a parser can
/// be tested on the fixtures as they are.
pub const ADDRESS: &str = "127.0.0.1:51515";
pub const TEMP_DIR: &str = "/tmp/kopia-server-test";
pub const SERVED_FINGERPRINT: &str =
    "abababababababababababababababababababababababababababababababab";
pub const SNAPSHOT_ID: &str = "0123456789abcdef0123456789abcdef";

/// Resolved at run time: CI runs this binary from an archive, where the checkout may be at
/// another path than the one it was compiled in. Cargo and nextest both set the variable.
fn fixture_path(name: &str) -> PathBuf {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").expect("run by cargo or nextest");
    PathBuf::from(manifest_dir)
        .join("tests/fixtures/server")
        .join(name)
}

/// Replace this server's address, tempdir and fingerprint, then each `extra` pair.
fn scrub(server: &KopiaServer, text: &str, extra: &[(&str, &str)]) -> String {
    let address = server.url.split_once("://").expect("url has a scheme").1;
    let mut out = text
        .replace(address, ADDRESS)
        .replace(&path_str(server.dir.path()), TEMP_DIR);
    if !server.fingerprint.is_empty() {
        out = out.replace(&server.fingerprint, SERVED_FINGERPRINT);
    }
    for (from, to) in extra {
        out = out.replace(from, to);
    }
    out
}

/// The stored fixture, after replacing it with `actual` when blessing.
fn stored(name: &str, actual: &str) -> String {
    let path = fixture_path(name);
    if std::env::var_os("KOPIUR_BLESS").is_some() {
        std::fs::write(&path, format!("{}\n", actual.trim_end())).expect("write fixture");
    }
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Assert that kopia's stderr is exactly fixture `name`.
pub fn assert_stderr(server: &KopiaServer, name: &str, stderr: &str, extra: &[(&str, &str)]) {
    let actual = scrub(server, stderr, extra);
    assert_eq!(
        actual.trim_end(),
        stored(name, &actual).trim_end(),
        "kopia's stderr no longer matches fixture {name}"
    );
}

/// Assert that kopia's JSON output equals fixture `name`, ignoring key order.
pub fn assert_json(server: &KopiaServer, name: &str, stdout: &str, extra: &[(&str, &str)]) {
    let actual = scrub(server, stdout, extra);
    let parse = |text: &str| -> Value { serde_json::from_str(text).expect("JSON") };
    assert_eq!(
        parse(&actual),
        parse(&stored(name, &actual)),
        "kopia's JSON no longer matches fixture {name}"
    );
}
