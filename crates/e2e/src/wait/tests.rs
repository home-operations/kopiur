use super::*;
use std::time::Duration;

/// A failure's diagnostics must never cost the failure itself: collection
/// that hangs (a slow apiserver, a log request that never returns) is cut off
/// at its budget with a note saying so, and the caller goes on to clean up
/// and report.
#[tokio::test]
async fn diagnostics_that_never_finish_are_cut_off_at_their_budget() {
    let out = diagnostics_within(Duration::from_millis(20), std::future::pending::<String>()).await;
    assert!(
        out.contains("timed out after 20ms"),
        "a hung collection must be reported as cut off: {out}"
    );
}

#[tokio::test]
async fn diagnostics_that_finish_in_budget_are_returned_whole() {
    let out = diagnostics_within(Duration::from_secs(5), async { "all of it".to_string() }).await;
    assert_eq!(out, "all of it");
}
