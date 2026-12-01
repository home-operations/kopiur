use super::*;

#[test]
fn exit_code_renders_cleanly() {
    assert_eq!(exit_code_desc(&Some(1)), "exit code 1");
    assert_eq!(exit_code_desc(&Some(137)), "exit code 137");
    assert_eq!(
        exit_code_desc(&None),
        "no exit code (process killed by a signal)"
    );
}

#[test]
fn keeps_a_plain_error_line_unchanged() {
    assert_eq!(
        humanize_tail("repository is locked by another process"),
        "repository is locked by another process"
    );
}

#[test]
fn drops_progress_and_strips_volatile_temp_path() {
    // The plan's named fixture: progress interleaved with the real error,
    // which carries a random `.shards.tmp.<hex>` segment.
    let raw = "| 3 hashing, 1092 hashed (2.1 GB), 0 cached, uploaded 1.9 GB (95.0%) 12s left\n\
                   ERROR unable to create directory /repo/.shards.tmp.9f3ac1: permission denied";
    let out = humanize_tail(raw);
    assert_eq!(out, "unable to create directory /repo: permission denied");
    assert!(!out.contains(".tmp"), "{out}");
    assert!(!out.contains(".shards"), "{out}");
    assert!(!out.contains("9f3ac1"), "{out}");
    assert!(out.contains("permission denied"), "{out}");
}

#[test]
fn strips_bare_tmp_hex_segment() {
    let out = humanize_tail("wrote /cache/.tmp.a1b2 then failed to sync");
    assert!(!out.contains(".tmp"), "{out}");
    assert!(!out.contains("a1b2"), "{out}");
    assert!(out.contains("failed to sync"), "{out}");
}

#[test]
fn prefers_the_error_line_over_informational_ones() {
    let raw = "Snapshotting app@host:/pvc/data ...\n\
                   uploaded 500 MB (100.0%)\n\
                   ERROR upload error: connection reset by peer";
    assert_eq!(humanize_tail(raw), "upload error: connection reset by peer");
}

#[test]
fn collapses_carriage_return_progress_overwrites() {
    // kopia overwrites one physical line with \r; only the final segment shows.
    let raw = "hashing 10%\rhashing 50%\rhashing 100%\nERROR unable to open repository: dial tcp: connection refused";
    assert_eq!(
        humanize_tail(raw),
        "unable to open repository: dial tcp: connection refused"
    );
}

#[test]
fn empty_stderr_is_reported_not_blank() {
    assert_eq!(humanize_tail(""), "(kopia produced no stderr)");
    assert_eq!(humanize_tail("   \n  \n"), "(kopia produced no stderr)");
}

#[test]
fn keeps_last_few_when_no_explicit_error_keyword() {
    // No error keyword anywhere → fall back to the last signal lines.
    let raw = "step one\nstep two\nstep three\nstep four";
    assert_eq!(humanize_tail(raw), "step two; step three; step four");
}

#[test]
fn real_classifier_fixtures_survive_humanization() {
    // The strings the classifier is tested on must remain readable and keep
    // the substrings that make them actionable.
    for (raw, needle) in [
        ("invalid repository password", "invalid repository password"),
        (
            "ERROR error connecting to repository: dial tcp ...",
            "connecting to repository",
        ),
        (
            "unable to open repository: lookup minio.storage.svc on 10.96.0.10:53: no such host",
            "no such host",
        ),
        ("x509: certificate signed by unknown authority", "x509"),
        (
            "repository not initialized in the provided storage",
            "not initialized",
        ),
        (
            "can't connect to storage: error retrieving storage config from bucket \"kopiur\": Access Denied",
            "access denied",
        ),
    ] {
        let out = humanize_tail(raw);
        assert!(
            out.to_ascii_lowercase().contains(needle),
            "humanized {out:?} lost {needle:?}"
        );
    }
}
