use super::*;

#[test]
fn classify_respects_threshold_and_disable_sentinel() {
    assert_eq!(
        classify_index_blob_health(0, 1000),
        IndexBlobHealth::Healthy
    );
    assert_eq!(
        classify_index_blob_health(1000, 1000),
        IndexBlobHealth::Healthy
    );
    assert_eq!(
        classify_index_blob_health(1001, 1000),
        IndexBlobHealth::TooMany {
            count: 1001,
            threshold: 1000
        }
    );
    // 0 (and negatives, which the webhook rejects but we guard anyway) disable.
    assert_eq!(
        classify_index_blob_health(50_000, 0),
        IndexBlobHealth::Healthy
    );
    assert_eq!(
        classify_index_blob_health(50_000, -1),
        IndexBlobHealth::Healthy
    );
}

#[test]
fn unhealthy_sets_false_condition_and_fires_event_once() {
    // First crossing: condition flips False AND an event is produced.
    let first = reconcile_index_blob_health(&[], 1448, 1000, Some(3));
    let c = first
        .conditions
        .iter()
        .find(|c| c.type_ == INDEX_BLOB_HEALTH_CONDITION)
        .unwrap();
    assert_eq!(c.status, "False");
    assert_eq!(c.reason, TOO_MANY_INDEX_BLOBS_REASON);
    let ev = first.event.expect("event on first crossing");
    assert_eq!(ev.reason, TOO_MANY_INDEX_BLOBS_REASON);
    assert!(ev.message.contains("1448"));
    assert!(ev.message.contains("takeoverPolicy: Force"));
    // #258: the reporter arrived here having already ruled out both of the original
    // remedies — maintenance was running, and raising the threshold only hides the
    // number. The epoch-advance gate was the actual cause, so the message must name it;
    // a warning whose every suggestion is a dead end is worse than no warning.
    assert!(
        ev.message.contains("spec.parameters.epoch.minDuration"),
        "the epoch remedy must be offered: {}",
        ev.message
    );

    // Still unhealthy on the next reconcile: condition stays False, NO new event.
    let again = reconcile_index_blob_health(&[cond("False")], 1500, 1000, Some(3));
    assert!(
        again.event.is_none(),
        "event must fire on transition only, not every reconcile"
    );
}

#[test]
fn healthy_sets_true_condition_and_no_event() {
    let upd = reconcile_index_blob_health(&[cond("False")], 10, 1000, Some(3));
    let c = upd
        .conditions
        .iter()
        .find(|c| c.type_ == INDEX_BLOB_HEALTH_CONDITION)
        .unwrap();
    assert_eq!(c.status, "True");
    assert_eq!(c.reason, INDEX_BLOBS_HEALTHY_REASON);
    assert!(upd.event.is_none());
}

#[test]
fn disabled_threshold_never_warns() {
    let upd = reconcile_index_blob_health(&[], 99_999, 0, Some(1));
    let c = upd
        .conditions
        .iter()
        .find(|c| c.type_ == INDEX_BLOB_HEALTH_CONDITION)
        .unwrap();
    assert_eq!(c.status, "True", "0 disables the warning");
    assert!(upd.event.is_none());
}
