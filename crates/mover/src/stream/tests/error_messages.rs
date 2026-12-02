//! What a failed stream run says: kopia read timeouts, broken sinks and
//! the consumer's last words, and the stdin-holding consumer wrapper.

use super::*;

/// A kopia-side timeout during a stream restore must name
/// `spec.target.streamExec.workloadExec.timeout`, not kopia's argv (#451).
///
/// Deleting `run_streaming_stdout` in favour of `run_raw_streaming` handed
/// `show_to` a second, invisible budget: the mover derives `default_timeout` from
/// `spec.options.operationTimeout`, so a user who set that for unrelated reasons
/// would have seen a large stream restore fail with a `Timeout` quoting
/// `show <oid>` and a seconds count — the exact blames-the-wrong-knob failure the
/// exec-start split exists to eliminate. `show_to` now takes the CONSUMER's own
/// budget, and the expiry is translated by `object_read_failure_message`.
#[test]
fn a_kopia_read_timeout_names_the_stream_target_field() {
    let msg = object_read_failure_message(
        "postgres.sql",
        &kopiur_kopia::KopiaError::Timeout {
            args: "show k1234/postgres.sql".into(),
            seconds: 7200,
        },
    );
    // what
    assert!(msg.contains("postgres.sql"), "{msg}");
    assert!(msg.contains("7200s"), "{msg}");
    assert!(msg.contains("stopped mid-stream"), "{msg}");
    // why the operator should care: the consumer got a truncated input
    assert!(msg.contains("partial load"), "{msg}");
    // fix — the field the user actually set, NOT kopia's argv
    assert!(
        msg.contains("spec.target.streamExec.workloadExec.timeout"),
        "{msg}"
    );
    assert!(
        !msg.contains("operationTimeout"),
        "the consumer's own budget bounds this, not the client-wide one: {msg}"
    );
    assert!(
        !msg.contains("show k1234"),
        "kopia's argv is not a knob the user can turn: {msg}"
    );
}

/// Every other read failure passes the underlying error through verbatim — the
/// translation is for the timeout alone, which is the only one whose cause is a
/// kopiur-imposed budget rather than something kopia reports.
#[test]
fn other_object_read_failures_pass_the_kopia_error_through() {
    let msg = object_read_failure_message(
        "postgres.sql",
        &kopiur_kopia::KopiaError::EmptyOutput {
            context: "show".into(),
            stderr_tail: "error: object not found".into(),
        },
    );
    assert!(msg.contains("postgres.sql"), "{msg}");
    assert!(msg.contains("object not found"), "{msg}");
    assert!(
        !msg.contains("workloadExec.timeout"),
        "a non-timeout must not point at the timeout knob: {msg}"
    );
}

/// The `>295 s consumer is not killed` guarantee, pinned without a cluster.
///
/// kube (4.x and 5.x) infers a 295 s `write_timeout`, which `hyper_timeout::TimeoutConnector`
/// applies PER WRITE and enforces by tearing the connection down. On a `streamExec`
/// restore kopiur is the writer (`kopia show` piped into the consumer's stdin), so a
/// `psql` legitimately backpressuring on one enormous statement for five minutes
/// would kill the restore — and the transport error would read as though the user's
/// command had timed out, when the budget was kopiur's own.
///
/// The real e2e proof costs five minutes of wall clock on every CI shard, for a
/// property that is entirely decided by two field assignments. This asserts those
/// instead: the default really does carry a finite write timeout (so the clearing is
/// load-bearing, not decoration), and after `clear_exec_timeouts` both per-request
/// timeouts are gone while `connect_timeout` survives.
#[test]
fn the_exec_client_config_carries_no_write_timeout() {
    let mut config = kube::Config::new("https://example.invalid".parse().expect("a valid url"));

    // Guard against the test silently becoming vacuous: if a future kube release
    // defaults `write_timeout` to None, clearing it proves nothing and this test
    // must be re-pointed at whatever the new bound is.
    assert!(
        config.write_timeout.is_some(),
        "kube still defaults to a finite write_timeout; if this fails, the timeout \
         this guards moved and the comment above is stale"
    );
    let connect = config.connect_timeout;

    clear_exec_timeouts(&mut config);

    assert!(
        config.write_timeout.is_none(),
        "a consumer that backpressures longer than kube's default must not be killed"
    );
    assert!(
        config.read_timeout.is_none(),
        "an exec/attach session must not carry a per-read timeout either"
    );
    assert_eq!(
        config.connect_timeout, connect,
        "connect_timeout is deliberately kept: a connection that cannot be \
         established should fail fast"
    );
}

/// The consumer's stderr must reach the error on a broken sink.
///
/// Regression guard with a scar: a `streamExec` restore reported only a transport
/// error while the command's own explanation sat captured-and-discarded in a local.
#[test]
fn a_broken_sink_carries_the_consumers_last_words() {
    let err = kopiur_kopia::KopiaError::OutputSink {
        args: "show kfile".into(),
        source: std::io::Error::from(std::io::ErrorKind::BrokenPipe),
    };
    let msg = super::consumer_failure_detail(
        "dump.sql",
        &err,
        "sh: can't create /tmp/restored.sql: Read-only file system\n",
        &super::ExecVerdict::NoStatus,
    );
    assert!(
        msg.contains("can't create /tmp/restored.sql"),
        "the consumer's stderr must survive: {msg}"
    );
    assert!(msg.contains("dump.sql"), "names the file: {msg}");
}

/// A broken sink with a SILENT consumer still says where to look next, rather
/// than leaving the reader with a bare "broken pipe".
#[test]
fn a_silent_broken_sink_still_points_somewhere() {
    let err = kopiur_kopia::KopiaError::OutputSink {
        args: "show kfile".into(),
        source: std::io::Error::from(std::io::ErrorKind::BrokenPipe),
    };
    let msg =
        super::consumer_failure_detail("dump.sql", &err, "   \n  ", &super::ExecVerdict::NoStatus);
    assert!(
        msg.contains("exited before the transfer finished"),
        "explains the mechanism: {msg}"
    );
    assert!(
        msg.contains("no exit status"),
        "says the exec status was unavailable rather than staying silent: {msg}"
    );
    assert!(
        msg.contains("mover Job's logs"),
        "names the next place to look: {msg}"
    );
}

/// A kopia-side TIMEOUT keeps naming the user's own field, and does not acquire
/// consumer-exit language it has not earned.
#[test]
fn a_timeout_is_not_reframed_as_a_consumer_exit() {
    let err = kopiur_kopia::KopiaError::Timeout {
        args: "show kfile".into(),
        seconds: 300,
    };
    let msg = super::consumer_failure_detail("dump.sql", &err, "", &super::ExecVerdict::NoStatus);
    assert!(
        msg.contains("workloadExec.timeout"),
        "still names the field the user set: {msg}"
    );
    assert!(
        !msg.contains("exited before the transfer finished"),
        "must not claim the consumer exited: {msg}"
    );
}

/// The exec verdict is the authoritative "why" and must reach the message.
#[test]
fn the_exec_verdict_explains_a_broken_sink() {
    let err = kopiur_kopia::KopiaError::OutputSink {
        args: "show kfile".into(),
        source: std::io::Error::from(std::io::ErrorKind::BrokenPipe),
    };
    let msg = super::consumer_failure_detail(
        "dump.sql",
        &err,
        "",
        &super::ExecVerdict::Failed("command terminated with exit code 2".into()),
    );
    assert!(
        msg.contains("exit code 2"),
        "carries the exec status: {msg}"
    );
    assert!(
        !msg.contains("no exit status"),
        "must not also claim there was no status: {msg}"
    );
}

/// A command that SUCCEEDS while our write is still going is the "stopped reading
/// early" shape, not a contradiction — and the message must say which.
#[test]
fn a_successful_command_beside_a_broken_sink_names_the_early_exit() {
    let err = kopiur_kopia::KopiaError::OutputSink {
        args: "show kfile".into(),
        source: std::io::Error::from(std::io::ErrorKind::BrokenPipe),
    };
    let msg = super::consumer_failure_detail("dump.sql", &err, "", &super::ExecVerdict::Success);
    assert!(
        msg.contains("exited successfully before the transfer finished"),
        "names the real shape: {msg}"
    );
}

/// The consumer's argv is wrapped so a shell stays alive holding stdin.
///
/// Not cosmetic: unwrapped, Kubernetes exec silently truncated an 8 MiB payload to
/// 131,072 bytes while `write_all` returned Ok. See `stdin_holding_command`.
#[test]
fn the_consumer_command_is_wrapped_to_hold_stdin_open() {
    let argv = vec!["psql".to_string(), "-d".to_string(), "mydb".to_string()];
    let got = super::stdin_holding_command(&argv);
    assert_eq!(got[0], "sh");
    assert_eq!(got[1], "-c");
    // TWO statements: the trailing `exit $?` both propagates the exit code and
    // defeats the shell's exec-the-last-command optimisation, which is what
    // re-creates the truncating shape.
    assert_eq!(got[2], r#""$@"; exit $?"#);
    assert!(
        got[2].contains("; exit $?"),
        "must stay two statements: {:?}",
        got[2]
    );
    assert_eq!(got[3], super::STREAM_WRAPPER_ARGV0, "$0 names itself");
    assert_eq!(&got[4..], &argv[..], "argv follows verbatim as $1..");
}

/// argv rides as positional parameters, never interpolated into the script, so an
/// argument carrying shell metacharacters cannot be re-parsed as shell syntax.
#[test]
fn a_hostile_argument_cannot_become_shell_syntax() {
    let argv = vec![
        "psql".to_string(),
        "-c".to_string(),
        "SELECT 1; rm -rf /".to_string(),
    ];
    let got = super::stdin_holding_command(&argv);
    // The script text is a fixed string — it never grows with user input.
    assert_eq!(got[2], r#""$@"; exit $?"#);
    assert!(
        !got[2].contains("rm -rf"),
        "user input must not reach the script text: {:?}",
        got[2]
    );
    // And the hostile argument survives intact as ONE argument.
    assert_eq!(got.last().unwrap(), "SELECT 1; rm -rf /");
    assert_eq!(got.len(), 4 + argv.len(), "no splitting, no extra args");
}

/// An empty consumer argv is still a well-formed wrapper (admission rejects empty
/// commands, so this pins the shape rather than endorsing the input).
#[test]
fn wrapping_an_empty_argv_is_still_well_formed() {
    let got = super::stdin_holding_command(&[]);
    assert_eq!(got.len(), 4);
    assert_eq!(got[0], "sh");
    assert_eq!(got[3], super::STREAM_WRAPPER_ARGV0);
}
