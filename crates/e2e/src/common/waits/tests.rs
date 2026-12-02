use super::*;

fn status() -> serde_json::Value {
    serde_json::json!({
        "phase": "Ready",
        "conditions": [
            { "type": "Ready", "status": "True", "reason": "Connected" },
            { "type": "Stalled", "status": "False" }
        ]
    })
}

#[test]
fn condition_field_returns_present_field() {
    let s = status();
    assert_eq!(
        condition_field(&s, "Ready", "status").as_deref(),
        Some("True")
    );
    assert_eq!(
        condition_field(&s, "Ready", "reason").as_deref(),
        Some("Connected")
    );
    assert_eq!(
        condition_field(&s, "Stalled", "status").as_deref(),
        Some("False")
    );
}

#[test]
fn condition_field_is_none_for_absent_type_or_field() {
    let s = status();
    assert_eq!(condition_field(&s, "Reconciling", "status"), None);
    assert_eq!(condition_field(&s, "Stalled", "reason"), None);
    assert_eq!(
        condition_field(&serde_json::Value::Null, "Ready", "status"),
        None
    );
    assert_eq!(
        condition_field(&serde_json::json!({}), "Ready", "status"),
        None
    );
}

#[test]
fn status_of_reads_status_or_null() {
    let with = serde_json::json!({ "metadata": {}, "status": { "phase": "Ready" } });
    assert_eq!(status_of(&with), serde_json::json!({ "phase": "Ready" }));
    let without = serde_json::json!({ "metadata": {} });
    assert_eq!(status_of(&without), serde_json::Value::Null);
}
