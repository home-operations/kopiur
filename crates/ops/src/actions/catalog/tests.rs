use super::*;
use chrono::TimeZone;

#[test]
fn scan_patch_sets_the_promoted_annotation() {
    let now = chrono::Utc.with_ymd_and_hms(2026, 9, 8, 12, 0, 0).unwrap();
    let v = scan_patch(now);
    assert_eq!(
        v["metadata"]["annotations"][kopiur_api::consts::CATALOG_SCAN_REQUESTED_ANNOTATION],
        "2026-09-08T12:00:00Z"
    );
}

#[test]
fn the_patch_touches_nothing_but_that_one_annotation() {
    // A merge patch that carried anything else would silently rewrite spec
    // or clobber annotations the controller owns.
    let now = chrono::Utc.with_ymd_and_hms(2026, 9, 8, 12, 0, 0).unwrap();
    let v = scan_patch(now);
    assert_eq!(
        v,
        serde_json::json!({
            "metadata": {
                "annotations": {
                    "kopiur.home-operations.com/catalog-scan-requested-at":
                        "2026-09-08T12:00:00Z"
                }
            }
        })
    );
}

#[test]
fn the_returned_token_is_the_value_that_was_stamped() {
    // `request_scan` reports what it wrote; the reconciler honors that
    // exact string, so a drift here would make the report a lie.
    let now = chrono::Utc.with_ymd_and_hms(2026, 9, 8, 12, 0, 0).unwrap();
    assert_eq!(
        serde_json::Value::String(token(now)),
        scan_patch(now)["metadata"]["annotations"]
            [kopiur_api::consts::CATALOG_SCAN_REQUESTED_ANNOTATION]
    );
}

#[test]
fn sub_second_requests_collapse_onto_one_token() {
    // Second precision is deliberate: the token is honored once, and a
    // burst of clicks must not recreate the bootstrap Job per click.
    let base = chrono::Utc.with_ymd_and_hms(2026, 9, 8, 12, 0, 0).unwrap();
    let later = base + chrono::Duration::milliseconds(400);
    assert_eq!(token(base), token(later));
    assert_ne!(token(base), token(base + chrono::Duration::seconds(1)));
}
