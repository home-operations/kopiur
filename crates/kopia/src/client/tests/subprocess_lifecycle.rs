//! Subprocess lifecycle: timed-out children are reaped, and the stdin
//! runner's finalize budget and abort rules (#451).

use super::*;

// --- timed-out subprocess reaping (Greptile P1 on PR #287): the timeout branch
// used `start_kill()` and returned immediately, so the SIGKILLed kopia child was
// never `wait()`ed — a zombie per attempt, for the parent's whole lifetime. With
// the controller's 120s default_timeout, a hung backend would mint zombies on
// every retry. The child must be killed AND reaped before Timeout returns. ---
#[cfg(target_os = "linux")]
#[tokio::test]
async fn timed_out_child_is_killed_and_reaped_not_left_a_zombie() {
    use std::time::Duration;

    // A shim standing in for `kopia`: records its PID, then hangs far past the
    // timeout.
    let dir = std::env::temp_dir().join(format!("kopiur-reap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let shim = dir.join("kopia");
    let pid_file = dir.join("pid");
    let _ = std::fs::remove_file(&pid_file);
    crate::testutil::write_executable(
        &shim,
        "#!/bin/sh\necho $$ > \"$KOPIUR_REAP_PID\"\nsleep 300\n",
    );

    let client = KopiaClient::builder()
        .binary(&shim)
        .env("KOPIUR_REAP_PID", pid_file.to_str().unwrap())
        .default_timeout(Duration::from_millis(300))
        .build();

    let err = client
        .runner
        .run_ok(&["repository".into(), "status".into()])
        .await
        .expect_err("the hanging shim must time out");
    assert!(
        matches!(err, KopiaError::Timeout { .. }),
        "expected Timeout, got {err:?}"
    );

    let pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("the shim wrote its PID before hanging")
        .trim()
        .parse()
        .unwrap();

    // The child must be reaped BEFORE Timeout returns (`kill().await` =
    // SIGKILL + wait), so this immediate — deliberately un-polled — check is
    // deterministic: /proc/<pid> is already gone. On the pre-fix code
    // (`start_kill()` + return) the child is still present here as a dying/
    // zombie process; tokio's SIGCHLD-driven orphan reaper only cleans it up
    // best-effort LATER, and this assertion runs synchronously before the
    // signal driver can — pinning the deterministic-reap contract rather than
    // the racy transient.
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        let state = stat
            .rsplit(") ")
            .next()
            .and_then(|rest| rest.chars().next())
            .unwrap_or('?');
        panic!(
            "timed-out kopia child (pid {pid}) still present (state '{state}') when \
             Timeout returned — killed but not reaped before returning"
        );
    }
}

// --- the stdin runner's finalize budget (#451) ------------------------------

/// `run_with_stdin` used to call `child.wait()` with no timeout at all, so a
/// kopia wedged finalizing a manifest pinned the mover Job forever. The budget
/// is now always finite, with the caller's value winning over the client's
/// default and a named constant as the floor of last resort.
#[test]
fn the_stdin_finalize_budget_is_never_unbounded() {
    use std::time::Duration;

    // Neither the caller nor the client sets one: still bounded.
    let bare = KopiaClient::builder().build();
    assert_eq!(bare.default_timeout(), None);
    assert_eq!(
        bare.runner.finalize_budget(None),
        crate::client::DEFAULT_STDIN_FINALIZE_TIMEOUT
    );

    // The client's `default_timeout` is honoured when the caller has no opinion.
    let timed = KopiaClient::builder()
        .default_timeout(Duration::from_secs(120))
        .build();
    assert_eq!(timed.runner.finalize_budget(None), Duration::from_secs(120));

    // The caller's budget wins over both — the mover derives it from the
    // producer's own `workloadExec.timeout` plus the grace, which can legitimately
    // exceed the client default for a multi-hour dump.
    assert_eq!(
        timed
            .runner
            .finalize_budget(Some(Duration::from_secs(7200))),
        Duration::from_secs(7200)
    );
    assert_eq!(
        bare.runner.finalize_budget(Some(Duration::from_secs(30))),
        Duration::from_secs(30)
    );
    assert!(crate::client::STDIN_FINALIZE_GRACE > Duration::ZERO);
}

/// The "an empty dump is a failure" rule, as a pure decision (#451).
///
/// It lives in `classify_fed` rather than in each producer so there is exactly
/// one place that can get it wrong, and so it is assertable without spawning
/// kopia. A producer that exits 0 having written nothing almost certainly failed
/// and its exit status cannot be trusted to say so: `pg_dump` exits 0 against an
/// instance whose credentials see no databases, and `sh -c 'a | b'` reports only
/// `b`'s status.
#[test]
fn a_zero_byte_commit_is_classified_as_an_abort() {
    use crate::client::stdin::{AbortReason, FedVerdict, classify_fed};

    // Zero bytes reported as SUCCESS ⇒ abort, with its own named reason.
    match classify_fed(Ok(StdinOutcome::Commit { bytes: 0 })) {
        FedVerdict::Abort(AbortReason::WroteNothing) => {}
        other => panic!("a zero-byte commit must abort, got {other:?}"),
    }
    // One byte is enough to be a real dump — the rule is emptiness, not size.
    match classify_fed(Ok(StdinOutcome::Commit { bytes: 1 })) {
        FedVerdict::Commit { bytes: 1 } => {}
        other => panic!("a non-empty commit must commit, got {other:?}"),
    }
    // An explicit producer failure keeps its own reason, distinct from emptiness:
    // the two produce different messages and an operator needs to tell them apart.
    match classify_fed(Ok(StdinOutcome::Abort)) {
        FedVerdict::Abort(AbortReason::ProducerFailed) => {}
        other => panic!("an explicit abort must stay ProducerFailed, got {other:?}"),
    }
    // The producer's own error is returned VERBATIM — kopia's stderr would only
    // describe the kill the runner just performed, not the cause.
    let cause = KopiaError::EmptyOutput {
        context: "synthetic".into(),
        stderr_tail: String::new(),
    };
    match classify_fed(Err(cause)) {
        FedVerdict::Abort(reason) => {
            let err = reason.into_error("snapshot create".into(), "kopia was killed");
            assert!(
                matches!(err, KopiaError::EmptyOutput { .. }),
                "the producer's error must survive, got {err:?}"
            );
        }
        other => panic!("a producer error must abort, got {other:?}"),
    }
}

/// Both abort reasons classify TERMINAL (`Unknown` ⇒ `is_retryable() == false`),
/// so the OPERATOR does not treat the run as retryable and
/// `status.failure.retryRecommended` reports it honestly.
///
/// This is deliberately NOT a claim that the Kubernetes Job stops retrying. The
/// mover exits non-zero and the Job's own `backoffLimit` (default 2) may schedule
/// replacement pods that re-exec the producer's command; nothing in the
/// controller reads `retryRecommended` today. Stopping the kubelet needs the Job
/// deleted, the way the wedged-pod path does.
#[test]
fn both_stdin_abort_reasons_are_non_retryable() {
    use crate::client::stdin::{FedVerdict, classify_fed};
    for fed in [
        Ok(StdinOutcome::Commit { bytes: 0 }),
        Ok(StdinOutcome::Abort),
    ] {
        let FedVerdict::Abort(reason) = classify_fed(fed) else {
            panic!("both must abort");
        };
        let err = reason.into_error("snapshot create".into(), "");
        assert!(
            !err.class().is_retryable(),
            "a failed stdin producer must not be retried: {err}"
        );
    }
}

/// The safety property is now STRUCTURAL: a producer cannot close kopia's stdin.
///
/// The runner's ownership of that pipe is what makes `StdinOutcome::Abort` able
/// to kill kopia before it ever sees EOF. A producer that called `shutdown()` on
/// a bare `ChildStdin` would hand kopia EOF while the runner still believed it
/// held the commit point, and the later kill would land on a kopia that had
/// already written a manifest for a TRUNCATED dump. `StdinWriter::poll_shutdown`
/// is a no-op, so `AsyncWriteExt::shutdown()` cannot reach the pipe — the bad
/// state is unrepresentable rather than merely untaken.
#[tokio::test]
async fn a_stdin_writer_shutdown_cannot_close_the_pipe() {
    use tokio::io::AsyncWriteExt;
    use tokio::process::Command;

    // `cat` echoes stdin, so stdout reaching EOF proves stdin was closed.
    let mut child = Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn cat");
    let mut raw = child.stdin.take().expect("stdin piped");
    let mut out = child.stdout.take().expect("stdout piped");

    {
        let mut writer = crate::client::StdinWriter(&mut raw);
        writer.write_all(b"payload\n").await.expect("write");
        // A producer doing the idiomatic thing at the end of a copy pipeline.
        writer.shutdown().await.expect("shutdown reports success");
    }

    // The pipe is STILL OPEN: `cat` echoed the payload but has not exited, so a
    // read past it would block. Prove it by reading exactly the payload back and
    // then observing that EOF has NOT arrived within a short window.
    let mut got = vec![0u8; 8];
    tokio::io::AsyncReadExt::read_exact(&mut out, &mut got)
        .await
        .expect("cat echoes the payload");
    assert_eq!(&got, b"payload\n");
    let mut more = [0u8; 1];
    let eof = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        tokio::io::AsyncReadExt::read(&mut out, &mut more),
    )
    .await;
    assert!(
        eof.is_err(),
        "stdin must still be open after a producer's shutdown() — got {eof:?}"
    );

    // Only the RUNNER closing it gives EOF, which is the commit point.
    drop(raw);
    assert_eq!(
        tokio::io::AsyncReadExt::read(&mut out, &mut more)
            .await
            .expect("read after the runner closes stdin"),
        0,
        "dropping the writer is what ends the stream"
    );
    let _ = child.wait().await;
}

// --- a non-UTF-8 stderr byte must never close kopia's stderr pipe ------------
//
// A UTF-8 line read errors on the first invalid byte; stopping the drain there
// drops the pipe's read end while kopia still runs, and its next stderr write
// hits EPIPE/SIGPIPE. Each shim writes `\xff\n`, then ~200 KiB more stderr (well
// past a 64 KiB pipe buffer, so a closed reader is guaranteed to bite), then
// succeeds. A killed shim exits by signal (`code == None`), which every runner
// reports as `NonZeroExit` — so success proves the process was not killed.

/// The shim body shared by the three runner tests below: bad byte, a flood of
/// stderr, then `tail` (the runner-specific success behaviour), exit 0.
#[cfg(unix)]
fn non_utf8_stderr_shim(tail: &str) -> crate::testutil::Shim {
    crate::testutil::shim(&format!(
        "#!/bin/sh\n\
         printf '\\377\\n' >&2\n\
         i=0\n\
         while [ $i -lt 2000 ]; do\n\
           echo \"progress line $i ................................................................\" >&2\n\
           i=$((i+1))\n\
         done\n\
         {tail}\n\
         exit 0\n"
    ))
}

#[cfg(unix)]
const CREATE_JSON: &str = r#"{"id":"k1","source":{"host":"h","userName":"u","path":"/stream/dump.sql"},"startTime":"2026-01-01T00:00:00Z","endTime":"2026-01-01T00:00:01Z"}"#;

/// The stdin-fed snapshot path (`StdioDrains`).
#[cfg(unix)]
#[tokio::test]
async fn a_non_utf8_stderr_byte_does_not_kill_a_stdin_snapshot() {
    use tokio::io::AsyncWriteExt;
    let s = non_utf8_stderr_shim(&format!("cat > /dev/null\necho '{CREATE_JSON}'"));
    let outcome = s
        .session()
        .snapshot_create_stdin_outcome_with(
            StdinSnapshot {
                source_path: "/stream/dump.sql",
                stdin_file: "dump.sql",
                tags: &BTreeMap::new(),
                override_source: None,
                opts: &SnapshotCreateOptions::default(),
                finalize_timeout: Some(std::time::Duration::from_secs(60)),
            },
            async |stdin: &mut StdinWriter<'_>| {
                stdin.write_all(b"payload").await.expect("write payload");
                Ok(StdinOutcome::Commit { bytes: 7 })
            },
        )
        .await
        .expect("the snapshot must succeed: kopia was not killed by a closed stderr");
    match outcome {
        SnapshotCreateOutcome::Created(r) => assert_eq!(r.id, "k1"),
        SnapshotCreateOutcome::Unchanged => panic!("expected Created"),
    }
}

/// The ordinary runner (`run_with_env`), through a PVC-style snapshot create.
#[cfg(unix)]
#[tokio::test]
async fn a_non_utf8_stderr_byte_does_not_kill_an_ordinary_run() {
    let s = non_utf8_stderr_shim(&format!("echo '{CREATE_JSON}'"));
    let outcome = s
        .session()
        .snapshot_create_outcome_with(
            "/data",
            &BTreeMap::new(),
            None,
            &SnapshotCreateOptions::default(),
        )
        .await
        .expect("the run must succeed despite a non-UTF-8 stderr byte");
    assert!(matches!(outcome, SnapshotCreateOutcome::Created(_)));
}

/// The raw streaming runner (`run_raw_streaming`: streamExec restore,
/// browse): stdout bytes arrive intact and the run succeeds.
#[cfg(unix)]
#[tokio::test]
async fn a_non_utf8_stderr_byte_does_not_kill_a_streaming_run() {
    let s = non_utf8_stderr_shim("printf 'object-bytes'");
    let mut sink: Vec<u8> = Vec::new();
    let n = s
        .session()
        .stream_session_cmd(
            &crate::SessionCmd::ShowObject {
                oid: crate::ObjectId::parse("k1").unwrap(),
            },
            &mut sink,
        )
        .await
        .expect("the stream must succeed despite a non-UTF-8 stderr byte");
    assert_eq!(n, 12);
    assert_eq!(sink, b"object-bytes");
}
