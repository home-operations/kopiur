use super::*;
use tokio::io::AsyncWriteExt as _;

fn stream_io(kind: io::ErrorKind) -> OpsError {
    OpsError::StreamIo {
        what: "streaming a test download".to_string(),
        source: io::Error::new(kind, "test"),
    }
}

// --- the sink -----------------------------------------------------------

#[tokio::test]
async fn an_exact_copy_is_accepted_and_counted() {
    let mut sink = ExactSink::new(Vec::new(), 5);
    sink.write_all(b"hello").await.expect("exactly the size");
    assert_eq!(sink.written(), 5);
    assert!(!sink.overran());
}

#[tokio::test]
async fn a_short_copy_is_visible_only_in_the_count() {
    // The sink cannot know the source ended early — that is the caller's
    // comparison, and this is the number it compares.
    let mut sink = ExactSink::new(Vec::new(), 11);
    sink.write_all(b"hello")
        .await
        .expect("a partial write is fine");
    assert_eq!(sink.written(), 5);
    assert!(!sink.overran(), "stopping early is not an overrun");
}

#[tokio::test]
async fn the_first_byte_past_the_promised_size_is_refused() {
    let mut sink = ExactSink::new(Vec::new(), 4);
    sink.write_all(b"abcd").await.expect("up to the size");
    let error = sink.write_all(b"e").await.expect_err("one byte too many");
    assert!(sink.overran());
    assert_eq!(sink.written(), 4, "nothing past the cap is accepted");
    assert!(error.to_string().contains("download-overrun"), "{error}");
    assert!(error.to_string().contains('4'), "{error}");
}

#[tokio::test]
async fn an_oversized_single_write_is_refused_whole_rather_than_truncated() {
    // A partial accept would put a torn record in the body and still leave
    // the count short; refusing the write is what makes the failure visible.
    let mut sink = ExactSink::new(Vec::new(), 3);
    let error = sink
        .write_all(b"abcdef")
        .await
        .expect_err("larger than the whole promise");
    assert!(sink.overran());
    assert_eq!(sink.written(), 0);
    assert!(error.to_string().contains("download-overrun"), "{error}");
}

#[tokio::test]
async fn the_progress_handle_tracks_the_same_count_the_sink_reports() {
    let mut sink = ExactSink::new(Vec::new(), 16);
    let progress = sink.progress();
    assert_eq!(progress.load(Ordering::Relaxed), 0);
    sink.write_all(b"1234").await.expect("write");
    assert_eq!(progress.load(Ordering::Relaxed), 4);
    assert_eq!(progress.load(Ordering::Relaxed), sink.written());
}

// --- the watchdog -------------------------------------------------------

#[tokio::test]
async fn a_source_that_stops_producing_is_abandoned() {
    // The failure the watchdog exists for: kopia (or the exec websocket)
    // wedges, so `poll_write` is never even called and no byte-count moves.
    // Without this the task would hold its ExecPermit forever.
    let progress = Arc::new(AtomicU64::new(0));
    let outcome: Copied<u64, OpsError> =
        under_watchdog(std::future::pending(), progress, Duration::from_millis(30)).await;
    assert!(matches!(outcome, Copied::Stalled), "{outcome:?}");
}

#[tokio::test]
async fn a_client_that_stops_draining_is_abandoned_by_the_same_watchdog() {
    // The other direction of silence: the reader never reads, the duplex
    // fills, writes stop completing, and the count therefore stops moving.
    // One mechanism covers both.
    let (writer, _never_read) = tokio::io::duplex(8);
    let mut sink = ExactSink::new(writer, 1024);
    let progress = sink.progress();
    let copy = async {
        sink.write_all(&[0u8; 512])
            .await
            .map_err(|source| OpsError::StreamIo {
                what: "test".to_string(),
                source,
            })
    };
    let outcome: Copied<(), OpsError> =
        under_watchdog(copy, progress, Duration::from_millis(30)).await;
    assert!(matches!(outcome, Copied::Stalled), "{outcome:?}");
}

#[tokio::test]
async fn a_copy_that_keeps_moving_is_never_abandoned() {
    let progress = Arc::new(AtomicU64::new(0));
    let ticker = progress.clone();
    let copy = async move {
        // Six advances across ~120ms, against a 30ms window: a transfer
        // slower than the window must still survive as long as it moves.
        for _ in 0..6 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            ticker.fetch_add(1, Ordering::Relaxed);
        }
        Ok::<_, OpsError>(6u64)
    };
    let outcome = under_watchdog(copy, progress, Duration::from_millis(30)).await;
    match outcome {
        Copied::Finished(Ok(n)) => assert_eq!(n, 6),
        other => panic!("a moving copy must not be abandoned: {other:?}"),
    }
}

#[tokio::test]
async fn a_copy_that_finishes_immediately_reports_its_own_result() {
    let progress = Arc::new(AtomicU64::new(0));
    let outcome = under_watchdog(
        async { Err::<(), _>(stream_io(io::ErrorKind::Other)) },
        progress,
        Duration::from_secs(60),
    )
    .await;
    assert!(matches!(outcome, Copied::Finished(Err(_))), "{outcome:?}");
}

// --- classification -----------------------------------------------------

fn classify_with(
    written: u64,
    overran: bool,
    stalled: bool,
    error: Option<&OpsError>,
) -> DownloadOutcome {
    classify(&CopyResult {
        expected: 100,
        written,
        overran,
        stalled,
        error,
    })
}

#[test]
fn a_complete_transfer_counts_nothing() {
    let outcome = classify_with(100, false, false, None);
    assert_eq!(outcome, DownloadOutcome::Complete);
    assert_eq!(outcome.metric(), None);
}

#[test]
fn a_cancelled_download_is_never_an_integrity_failure() {
    // The whole point of the ClientCancelled bucket: someone hitting Escape
    // on a 4 GB file must not ring the "the backup may be corrupt" alarm.
    for kind in [
        io::ErrorKind::BrokenPipe,
        io::ErrorKind::ConnectionReset,
        io::ErrorKind::UnexpectedEof,
    ] {
        let error = stream_io(kind);
        let outcome = classify_with(7, false, false, Some(&error));
        assert_eq!(outcome, DownloadOutcome::ClientCancelled, "{kind:?}");
        assert_eq!(
            outcome.metric(),
            Some(DownloadIncomplete::ClientCancelled),
            "{kind:?}"
        );
        assert!(
            !outcome.metric().expect("a cause").is_integrity_failure(),
            "{kind:?}"
        );
    }
}

#[test]
fn every_other_mid_stream_failure_still_counts_as_short() {
    // Only the client-gone kinds are excused. A wedged pod, a refused exec
    // or an unclassified IO error all leave a truncated file.
    for kind in [
        io::ErrorKind::Other,
        io::ErrorKind::PermissionDenied,
        io::ErrorKind::TimedOut,
    ] {
        let error = stream_io(kind);
        let outcome = classify_with(7, false, false, Some(&error));
        assert_eq!(outcome, DownloadOutcome::Short, "{kind:?}");
        assert_eq!(
            outcome.metric(),
            Some(DownloadIncomplete::Short),
            "{kind:?}"
        );
    }

    // A non-StreamIo failure is never a cancellation either.
    let exec = OpsError::SessionExec {
        what: "show kabc".into(),
        stderr: "unable to open object".into(),
    };
    assert_eq!(
        classify_with(7, false, false, Some(&exec)),
        DownloadOutcome::Short
    );
}

#[test]
fn a_clean_but_short_copy_is_short() {
    assert_eq!(classify_with(7, false, false, None), DownloadOutcome::Short);
}

#[test]
fn a_stall_is_reported_as_a_stall_but_counted_as_short() {
    // The client is left holding a body that stopped before its committed
    // length — the consequence is a short download; the cause is the log.
    let outcome = classify_with(7, false, true, None);
    assert_eq!(outcome, DownloadOutcome::Stalled);
    assert_eq!(outcome.metric(), Some(DownloadIncomplete::Short));
    assert_eq!(outcome.as_str(), "stalled");
    assert!(
        outcome
            .summary()
            .contains("KOPIUR_UI_DOWNLOAD_CHUNK_TIMEOUT"),
        "the log line must name the knob: {}",
        outcome.summary()
    );
}

#[test]
fn an_overrun_outranks_everything_else() {
    // kopia and the manifest disagreeing is a repository fact; it must not
    // be masked by whatever the transport did about it afterwards.
    let error = stream_io(io::ErrorKind::BrokenPipe);
    for (stalled, err) in [(false, None), (true, None), (false, Some(&error))] {
        let outcome = classify_with(100, true, stalled, err);
        assert_eq!(outcome, DownloadOutcome::Overrun);
        assert_eq!(outcome.metric(), Some(DownloadIncomplete::Overrun));
    }
}

#[test]
fn every_outcome_has_a_distinct_token_and_a_summary() {
    let all = [
        DownloadOutcome::Complete,
        DownloadOutcome::ClientCancelled,
        DownloadOutcome::Stalled,
        DownloadOutcome::Overrun,
        DownloadOutcome::Short,
    ];
    let tokens: std::collections::BTreeSet<_> = all.iter().map(|o| o.as_str()).collect();
    assert_eq!(tokens.len(), all.len(), "{tokens:?}");
    for outcome in all {
        assert!(!outcome.summary().is_empty(), "{outcome:?}");
    }
}
