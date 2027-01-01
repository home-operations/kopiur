use super::*;

// --- expiry IO bookkeeping -----------------------------------------------

fn api_err(code: u16) -> kube::Error {
    kube::Error::Api(Box::new(kube::core::Status {
        code,
        message: format!("status {code}"),
        ..Default::default()
    }))
}

#[test]
fn expiry_deletes_classify_404_as_done_and_everything_else_as_failed() {
    assert_eq!(classify_expiry_delete(Ok(())), ExpiryDelete::Deleted);
    assert_eq!(
        classify_expiry_delete::<()>(Err(api_err(404))),
        ExpiryDelete::AlreadyGone
    );
    assert!(matches!(
        classify_expiry_delete::<()>(Err(api_err(500))),
        ExpiryDelete::Failed(_)
    ));
    assert!(matches!(
        classify_expiry_delete::<()>(Err(api_err(403))),
        ExpiryDelete::Failed(_)
    ));
}

/// Every delete is attempted and counted; failures never abort the rest,
/// and any failure turns the scan into a retryable error AFTER the loop, so
/// `lastRefreshAt` is not stamped and the retry finishes the job.
#[test]
fn expiry_tally_attempts_all_and_errors_only_after_counting() {
    let mut tally = ExpiryTally::default();
    for d in [
        ExpiryDelete::Deleted,
        ExpiryDelete::Failed("boom 1".into()),
        ExpiryDelete::AlreadyGone,
        ExpiryDelete::Deleted,
        ExpiryDelete::Failed("boom 2".into()),
    ] {
        tally.record(d);
    }
    assert_eq!(tally.expired, 2);
    assert_eq!(tally.failed, 2);
    let err = tally.check(5).expect_err("failures must fail the scan");
    assert_eq!(err.class(), crate::error::ErrorClass::Transient);
    let Error::CatalogExpiryIncomplete {
        failed,
        attempted,
        first_error,
    } = err
    else {
        panic!("unexpected error {err:?}");
    };
    assert_eq!((failed, attempted), (2, 5));
    assert_eq!(first_error, "boom 1");

    let mut clean = ExpiryTally::default();
    clean.record(ExpiryDelete::Deleted);
    clean.record(ExpiryDelete::AlreadyGone);
    assert!(clean.check(2).is_ok());
}

// --- row identity parity --------------------------------------------------

/// A row read back from the CR `materialize_discovered` writes must key into
/// the SAME `perIdentity` bucket as the listing entry it came from — or an
/// out-of-window row would be ranked against the wrong identity's slots.
#[test]
fn a_materialized_rows_identity_matches_its_entrys_identity_key() {
    let owner = OwnerReference {
        api_version: "kopiur.home-operations.com/v1alpha1".into(),
        kind: "Repository".into(),
        name: "repo".into(),
        uid: "uid-1".into(),
        ..Default::default()
    };
    for source in [
        ("app", "billing", "/pvc/data"),
        ("shared", "db.east", "/stream/postgres.sql"),
        ("user@x", "host", "/path with spaces:and:colons"),
    ] {
        let e = entry("0123456789abcdef0123", source, t(10));
        let cr = discovered_snapshot(&owner, "ns", "repo", "uid-1", &e, None);
        let rows = rows_for(&direct(), "uid-1", &[cr]);
        assert_eq!(rows.len(), 1, "{source:?}");
        assert_eq!(
            rows[0].identity.as_deref(),
            Some(identity_key(&e.source).as_str()),
            "{source:?}"
        );
        assert_eq!(rows[0].host, Some(policy_host(source.1)));
        assert_eq!(rows[0].end_time, Some(e.end_time));
    }
}

/// A row without a recorded source path cannot be ranked (its identity is
/// unknown), but its hostname still classifies for placement.
#[test]
fn a_row_without_a_source_path_has_no_identity() {
    let owner = OwnerReference::default();
    let e = entry("abc", ("u", "h", "/p"), t(10));
    let mut cr = discovered_snapshot(&owner, "ns", "repo", "uid-1", &e, None);
    if let Some(info) = cr.status.as_mut().and_then(|s| s.snapshot.as_mut()) {
        info.identity.source_path = None;
    }
    let rows = rows_for(&direct(), "uid-1", &[cr]);
    assert_eq!(rows[0].identity, None);
    assert_eq!(rows[0].host, Some(policy_host("h")));
}
