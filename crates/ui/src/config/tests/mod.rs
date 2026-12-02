use super::*;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use http::header::HeaderName;
use kopiur_api::env::flag_bool;

use super::parse::parse_duration;
use super::resolve::{ALLOWED_SYSTEM_IDENTITY, SYSTEM_MASTERS};
use super::resolved::wire_bytes;
use serial_test::serial;

/// Parse a flag vector the way the process would. `#[serial]` because clap
/// consults the process environment for every `env = …` field on every
/// parse, and `set_var` in a sibling test is process-global.
fn parse(args: &[&str]) -> UiArgs {
    let mut argv = vec!["kopiur-ui"];
    argv.extend_from_slice(args);
    UiArgs::try_parse_from(argv).expect("args must parse")
}

/// The minimum viable header-mode configuration: a user header plus an
/// acknowledgement that there is no proxy secret. Tests that are not about
/// the proxy-secret rule build on this so they fail for their own reason.
fn header_mode(extra: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = vec![
        "--user-header".into(),
        "X-Forwarded-User".into(),
        "--acknowledge-no-proxy-secret".into(),
        "true".into(),
    ];
    v.extend(extra.iter().map(|s| (*s).to_string()));
    v
}

fn resolve(args: &[String]) -> Result<UiConfig, ConfigError> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    parse(&refs).resolve()
}

/// Write `bytes` to a uniquely-named temp file and return its path. Removed
/// by [`TempFile`]'s `Drop`.
struct TempFile(PathBuf);

impl TempFile {
    fn new(tag: &str, bytes: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "kopiur-ui-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, bytes).expect("temp file must be writable");
        Self(path)
    }
    fn as_str(&self) -> &str {
        self.0.to_str().expect("temp path must be UTF-8")
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

mod auth_resolution;
mod config_errors;
mod limits_and_dev_hatch;
mod value_parsers;
