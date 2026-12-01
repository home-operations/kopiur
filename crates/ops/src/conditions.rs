//! Reading kstatus conditions: when an object went wrong.

use chrono::{DateTime, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;

/// When the object's failure markers last changed: the newest transition time
/// among `Stalled=True` and `Ready=False` — what `io::set_ready` writes at the
/// failing transition. `None` while neither holds; never a last-success time,
/// which a later failure leaves unchanged and would make a new failure look old.
pub fn failing_since(conditions: &[Condition]) -> Option<DateTime<Utc>> {
    conditions
        .iter()
        .filter(|c| {
            (c.type_ == kopiur_api::consts::STALLED_CONDITION && c.status == "True")
                || (c.type_ == kopiur_api::consts::READY_CONDITION && c.status == "False")
        })
        .filter_map(transition_time)
        .max()
}

/// When one condition last changed status.
pub fn transition_time(c: &Condition) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp(c.last_transition_time.0.as_second(), 0)
}

#[cfg(test)]
mod tests;
