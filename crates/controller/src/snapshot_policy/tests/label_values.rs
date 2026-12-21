//! #887: a `SnapshotPolicy` name over 63 characters is stamped on its children
//! as the bounded `label_value`, and every reader selects on that same value.

use super::trigger::{TOKEN, cells_for, manual, trig_policy};
use crate::snapshot_policy::trigger::trigger_child;

#[test]
fn a_100_char_policys_trigger_child_carries_the_bounded_config_label() {
    let long = "p".repeat(100);
    let mut p = trig_policy(false, manual(TOKEN), serde_json::Value::Null);
    p.metadata.name = Some(long.clone());
    let cell = &cells_for(&p, TOKEN, &[])[0];
    let c = trigger_child(&p, TOKEN, cell);
    let labels = c.metadata.labels.as_ref().expect("labels");
    for (k, v) in labels {
        assert!(v.len() <= 63, "{k}={v} is {} chars", v.len());
    }
    assert_eq!(
        labels[crate::consts::CONFIG_LABEL],
        kopiur_api::naming::label_value(&long)
    );
}

#[test]
fn the_cascade_selects_the_children_the_writers_stamp() {
    let long = "p".repeat(100);
    assert_eq!(
        crate::snapshot_policy::cascade::policy_children_selector(&long),
        format!(
            "{}={}",
            crate::consts::CONFIG_LABEL,
            kopiur_api::naming::label_value(&long)
        )
    );
    assert_eq!(
        crate::snapshot_policy::cascade::policy_children_selector("pg"),
        format!("{}=pg", crate::consts::CONFIG_LABEL)
    );
}
