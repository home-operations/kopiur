use super::*;

fn check(cmd: KopiaCommand, args: &[&str]) -> Vec<ExtraArgViolation> {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    check_extra_args(cmd, &args)
}

#[test]
fn modeled_flag_is_refused_with_the_field_to_use_in_every_spelling() {
    for form in [&["--force-hash=100"][..], &["--force-hash", "100"]] {
        let v = check(KopiaCommand::SnapshotCreate, form);
        assert_eq!(v.len(), 1, "{form:?}: {v:?}");
        assert_eq!(v[0].flag.as_deref(), Some("force-hash"));
        assert_eq!(v[0].arg, form.join(" "));
        assert!(
            v[0].message
                .contains("SnapshotPolicy spec.upload.forceHashPercent"),
            "{}",
            v[0].message
        );
    }
}

#[test]
fn negated_boolean_resolves_to_the_flag() {
    let v = check(KopiaCommand::SnapshotCreate, &["--no-fail-fast"]);
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].flag.as_deref(), Some("fail-fast"));
    assert!(v[0].message.contains("spec.errorHandling.failFast"));
}

#[test]
fn owned_and_rejected_flags_explain_why() {
    let v = check(KopiaCommand::SnapshotCreate, &["--json"]);
    assert!(
        v[0].message.contains("controls `--json`"),
        "{}",
        v[0].message
    );
    let v = check(KopiaCommand::PolicySet, &["--keep-latest", "3"]);
    assert_eq!(v[0].arg, "--keep-latest 3");
    assert!(v[0].message.contains("SnapshotPolicy spec.retention"));
    let v = check(KopiaCommand::SnapshotCreate, &["--start-time=2020-01-01"]);
    assert!(v[0].message.ends_with("Fix: remove it"), "{}", v[0].message);
}

#[test]
fn short_alias_resolves() {
    let v = check(KopiaCommand::PolicySet, &["-p", "hunter2"]);
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].flag.as_deref(), Some("password"));
    let v = check(KopiaCommand::PolicySet, &["-phunter2"]);
    assert_eq!(v[0].arg, "-phunter2");
}

#[test]
fn unmodeled_global_and_unknown_flags_pass() {
    assert!(
        check(
            KopiaCommand::PolicySet,
            &[
                "--one-file-system=true",
                "--max-file-size",
                "10000",
                "--log-level=debug",
                "--some-future-flag",
                "7",
            ]
        )
        .is_empty()
    );
    assert!(check(KopiaCommand::SnapshotCreate, &["--send-snapshot-report"]).is_empty());
}

#[test]
fn stray_positionals_are_refused() {
    let v = check(KopiaCommand::PolicySet, &["/other/path"]);
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].flag, None);
    assert!(v[0].message.contains("second policy target"));
    // Everything after `--` is positional (and `--` itself is refused).
    let v = check(KopiaCommand::PolicySet, &["--", "--add-ignore=x"]);
    assert_eq!(v.len(), 2, "{v:?}");
    assert_eq!(v[1].arg, "--add-ignore=x");
}

/// Greptile on #717: Kopiur appends its own common flags
/// (`--no-auto-maintenance`) AFTER the extra args, so a `--` anywhere — even
/// as the last token — turns them into positionals and the run fails.
#[test]
fn end_of_flags_marker_is_refused_even_when_last() {
    for args in [&["--"][..], &["--log-level=debug", "--"], &["--", "x"]] {
        let v = check(KopiaCommand::SnapshotCreate, args);
        assert!(
            v.iter()
                .any(|x| x.arg == "--" && x.message.contains("`--`")),
            "{args:?}: {v:?}"
        );
    }
}

/// Same hazard: a valued flag ending the list would take Kopiur's
/// appended `--no-auto-maintenance` as its value.
#[test]
fn a_trailing_valued_flag_without_its_value_is_refused() {
    let v = check(KopiaCommand::PolicySet, &["--max-file-size"]);
    assert_eq!(v.len(), 1, "{v:?}");
    assert!(v[0].message.contains("needs a value"), "{}", v[0].message);
    // With its value it is fine, in both spellings.
    assert!(check(KopiaCommand::PolicySet, &["--max-file-size", "10"]).is_empty());
    assert!(check(KopiaCommand::PolicySet, &["--max-file-size=10"]).is_empty());
    // A short valued alias at the end is refused the same way.
    assert!(!check(KopiaCommand::PolicySet, &["-p"]).is_empty());
}

#[test]
fn a_boolean_never_swallows_the_next_token() {
    // `--fail-fast` is boolean, so `/x` after it is a positional, not its value.
    let v = check(
        KopiaCommand::SnapshotCreate,
        &["--send-snapshot-report", "/x"],
    );
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].arg, "/x");
}

/// Every backend maps to its own kopia subcommand, and only `from-config` has no
/// backend behind it.
#[test]
fn every_backend_has_its_own_storage_subcommand() {
    use crate::backend::Backend;
    use crate::kopia_flags::StorageBackend;
    let mapped: Vec<StorageBackend> = [
        "filesystem: { path: /repo }",
        "s3: { bucket: b }",
        "azure: { container: c }",
        "gcs: { bucket: b }",
        "b2: { bucket: b }",
        "sftp: { host: h, path: /p }",
        "webDav: { url: \"https://dav\" }",
        "rclone: { remotePath: \"r:p\" }",
        "gdrive: { folderId: f }",
        "kopiaServer: { url: \"https://kopia\", login: { username: u, hostname: h, \
         passwordSecretRef: { name: l } } }",
    ]
    .iter()
    .map(|yaml| StorageBackend::for_backend(&crate::testutil::from_yaml::<Backend>(yaml)))
    .collect();
    let mut expected = StorageBackend::ALL.to_vec();
    expected.retain(|b| *b != StorageBackend::FromConfig);
    assert_eq!(mapped, expected);
}
