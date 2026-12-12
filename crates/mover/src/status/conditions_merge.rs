//! **Pure** upsert of a mover's own condition(s) into a target's LIVE
//! `status.conditions` array (#871).
//!
//! A JSON merge patch REPLACES arrays, so a mover that PATCHed a bare
//! `conditions: [Verified]` (verify), `[LeaseOwned]` (maintenance) or `[Ready]`
//! (replication) wiped every other condition on the object — the controller's
//! `Ready`/`Reconciling`/`Stalled`/`LastRunSucceeded` — until the controller
//! re-folded them, which reads as a transient "Current" to Flux and resets every
//! `lastTransitionTime` on each run. Instead the reporter GETs the live object,
//! upserts ONLY the mover's own condition types with [`upsert_conditions`], and
//! PATCHes the whole merged array under a `metadata.resourceVersion`
//! precondition (retried on 409), built by [`conditions_patch_body`].

use serde_json::Value;

/// Upsert each of `own` into `live` by `type`: an existing condition of that
/// type is replaced in place — keeping its `lastTransitionTime` when its
/// `status` did not change, so the transition time means a real transition —
/// and a type absent from `live` is appended. Every other live condition (and
/// its transition time) is preserved untouched, in order.
pub fn upsert_conditions(live: &[Value], own: &[Value]) -> Vec<Value> {
    let mut merged = live.to_vec();
    for c in own {
        let type_ = c.get("type");
        match merged.iter_mut().find(|l| l.get("type") == type_) {
            Some(slot) => {
                let mut next = c.clone();
                if slot.get("status") == c.get("status")
                    && let (Some(ltt), Some(obj)) = (
                        slot.get("lastTransitionTime").cloned(),
                        next.as_object_mut(),
                    )
                {
                    obj.insert("lastTransitionTime".into(), ltt);
                }
                *slot = next;
            }
            None => merged.push(c.clone()),
        }
    }
    merged
}

/// The read-modify-write merge body for `body`, or `None` when `body` does not
/// touch `status.conditions` (no read is needed then — a plain merge patch of
/// scalars/maps cannot clobber a sibling writer).
///
/// `live_status` is the target's current `.status` (absent ⇒ no live
/// conditions); `resource_version` is the live object's, stamped as the
/// optimistic-concurrency precondition so a write that raced another writer is
/// rejected with 409 and re-read rather than silently dropping its update.
pub fn conditions_patch_body(
    body: &Value,
    live_status: Option<&Value>,
    resource_version: Option<&str>,
) -> Option<Value> {
    let own = body.get("status")?.get("conditions")?.as_array()?;
    let live = live_status
        .and_then(|s| s.get("conditions"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut out = body.clone();
    out["status"]["conditions"] = Value::Array(upsert_conditions(live, own));
    if let Some(rv) = resource_version {
        out["metadata"] = serde_json::json!({ "resourceVersion": rv });
    }
    Some(out)
}
