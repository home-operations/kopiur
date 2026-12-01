use super::*;
use crate::cli::{Cli, Command};
use chrono::TimeZone;
use clap::Parser;

fn at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 6, 11, 3, 0, 12).unwrap()
}

/// Parse a full command line and extract the RestoreArgs.
fn parse(args: &[&str]) -> RestoreArgs {
    let cli = Cli::try_parse_from(
        ["kubectl-kopiur", "restore"]
            .into_iter()
            .chain(args.iter().copied()),
    )
    .unwrap_or_else(|e| panic!("args {args:?} should parse: {e}"));
    match cli.command {
        Command::Restore(a) => *a,
        other => panic!("expected restore, got {other:?}"),
    }
}

fn parse_err(args: &[&str]) -> clap::Error {
    Cli::try_parse_from(
        ["kubectl-kopiur", "restore"]
            .into_iter()
            .chain(args.iter().copied()),
    )
    .expect_err("should not parse")
}

#[test]
fn missing_source_or_target_fails_at_parse_time() {
    let err = parse_err(&["--to-pvc", "x"]);
    assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    let err = parse_err(&["--from-snapshot", "s"]);
    assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    let err = parse_err(&[
        "--from-snapshot",
        "s",
        "--from-policy",
        "p",
        "--to-pvc",
        "x",
    ]);
    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    let err = parse_err(&["--from-snapshot", "s", "--to-pvc", "x", "--populator"]);
    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
}

#[test]
fn create_pvc_requires_an_explicit_size() {
    // The webhook refuses a created PVC without capacity; fail at parse
    // time with flag-level wording instead.
    let err = parse_err(&["--from-policy", "p", "--create-pvc", "x"]);
    assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
}

/// `--source-path` (#443 review wave 2, finding 3b): the per-PVC path
/// override, fromPolicy only. Any other source is a parse-time error, not a
/// silently dropped flag.
#[test]
fn source_path_is_refused_with_other_sources() {
    for source in [
        &["--from-snapshot", "snap1"][..],
        &["--identity", "u@h:/data", "--repository", "r"][..],
    ] {
        let mut argv = source.to_vec();
        argv.extend(["--source-path", "/pvc/x", "--to-pvc", "d"]);
        let err = parse_err(&argv);
        assert!(
            err.to_string().contains("--source-path"),
            "{source:?}: {err}"
        );
    }
}

#[test]
fn snapshot_id_excludes_point_in_time_selectors() {
    let err = parse_err(&[
        "--identity",
        "u@h",
        "--repository",
        "r",
        "--snapshot-id",
        "abc",
        "--as-of",
        "2026-01-01T00:00:00Z",
        "--to-pvc",
        "x",
    ]);
    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
}

#[test]
fn identity_requires_repository_and_as_of_conflicts_with_snapshot_ref() {
    let err = parse_err(&["--identity", "u@h", "--to-pvc", "x"]);
    assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    let err = parse_err(&[
        "--from-snapshot",
        "s",
        "--as-of",
        "2026-01-01T00:00:00Z",
        "--to-pvc",
        "x",
    ]);
    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
}

#[test]
fn identity_value_parses_user_host_and_optional_path() {
    let args = parse(&[
        "--identity",
        "pg@media:/pvc/data",
        "--repository",
        "nas",
        "--populator",
    ]);
    let id = args.identity.unwrap();
    assert_eq!(id.username, "pg");
    assert_eq!(id.hostname, "media");
    assert_eq!(id.source_path.as_deref(), Some("/pvc/data"));

    let args = parse(&[
        "--identity",
        "pg@media",
        "--repository",
        "nas",
        "--populator",
    ]);
    assert_eq!(args.identity.unwrap().source_path, None);

    for bad in ["nohost", "@h", "u@", "u@h:"] {
        let err = parse_err(&["--identity", bad, "--repository", "nas", "--populator"]);
        assert_eq!(err.kind(), clap::error::ErrorKind::ValueValidation, "{bad}");
    }
}

#[test]
fn yaml_output_uses_the_cluster_encoding_not_yaml_tags() {
    // The CLI must emit the cluster's plain-mapping encoding for
    // externally-tagged enums (never `!snapshotRef` YAML tags) so the
    // output is kubectl-applyable.
    let args = parse(&["--from-snapshot", "snap1", "--to-pvc", "data"]);
    let req = RestoreRequest::try_from(&args).expect("valid target flags");
    let restore = build_restore(&req, "media", at());
    let value = serde_json::to_value(&restore).unwrap();
    let yaml = crate::output::to_yaml(&value).unwrap();
    assert!(yaml.contains("snapshotRef:"), "{yaml}");
    assert!(yaml.contains("pvcRef:"), "{yaml}");
    assert!(!yaml.contains('!'), "no YAML enum tags allowed: {yaml}");
    // The emitter must not tag enums even when handed the typed value
    // directly: if a dependency bump turns tagging on, this catches it.
    let direct = crate::output::to_yaml(&restore).unwrap();
    assert_eq!(direct, yaml, "typed and JSON-Value YAML must match");
}
