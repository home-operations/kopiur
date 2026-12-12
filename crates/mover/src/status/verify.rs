//! `{ "status": ... }` merge bodies for a verification run's terminal PATCH
//! (flat or per-member stamp). Pure.

/// `{ "status": ... }` body for a successful verification.
///
/// `stamp_key: None` (the classic flat flow — one repository, one verification
/// member): stamp the flat `lastVerified` and a `Verified=True` condition. The
/// reporter upserts that condition into the policy's LIVE conditions (never
/// replacing the array — #871), so the controller's `Ready` & co. survive.
///
/// `stamp_key: Some(key)` (one cell of a (repository x member) grid: #368's
/// per-repository dimension, #456's per-member dimension, or both): stamp ONLY
/// `verificationStamps[<key>]`. A JSON merge patch merges *map keys* but
/// replaces *arrays*, so the entry-keyed map is what lets two concurrent cells
/// land without clobbering each other — writing the flat field or the
/// `status.verification` Vec from here would lose one cell's result (and the
/// flat field's grid meaning is the controller's MIN across cells, which one
/// mover cannot compute). No condition either: the conditions array is
/// replace-on-merge, so concurrent writers must not touch it — the controller
/// folds the stamps and owns conditions.
pub fn verify_ok_body(
    tier: &str,
    stamp_key: Option<&str>,
    now: &chrono::DateTime<chrono::Utc>,
) -> serde_json::Value {
    let ts = now.to_rfc3339();
    match stamp_key {
        None => serde_json::json!({
            "status": {
                "lastVerified": ts,
                "conditions": [{
                    "type": "Verified",
                    "status": "True",
                    "reason": "VerificationSucceeded",
                    "message": format!("{tier} verification succeeded"),
                    "lastTransitionTime": ts,
                    "observedGeneration": 0,
                }],
            }
        }),
        Some(key) => serde_json::json!({
            "status": {
                "verificationStamps": { key: ts },
            }
        }),
    }
}

/// The `{ "status": ... }` body for a failed verification, or `None` when this
/// run must not write one.
///
/// `stamp_key` is the SAME discriminator [`verify_ok_body`] takes, and for the
/// same reason:
///
/// * `None` (the classic flat flow — one repository, one verification member):
///   there is exactly ONE verify mover per policy, so it reports
///   `Verified=False` — upserted into the live conditions by the reporter, so
///   the controller's own rows are preserved (#871).
/// * `Some(_)` (one cell of a (repository x member) grid): write NOTHING. A
///   JSON merge patch REPLACES arrays, and #456's fan-out means N concurrent
///   movers per policy; a bare `conditions` array from each of them clobbers
///   its siblings and erases the controller's own `Ready` row. The success path
///   already omits the array for exactly this reason, so the failure path must
///   too — a writer that cannot write safely must not write.
///
/// A failed cell is NOT silent: its Job is `Failed` (pod logs retained to its
/// TTL, and `verify_step` reads the terminal state), its stamp is never
/// written, so the controller's fold cannot advance `lastVerified` for the
/// repository — which is what `kopiur_snapshot_verified` staleness alerting
/// watches — and the mover logs the classified error before exiting non-zero.
pub fn verify_failed_body(stamp_key: Option<&str>, message: &str) -> Option<serde_json::Value> {
    match stamp_key {
        Some(_) => None,
        None => Some(serde_json::json!({
            "status": {
                "conditions": [{
                    "type": "Verified",
                    "status": "False",
                    "reason": "VerificationFailed",
                    "message": message,
                    "lastTransitionTime": chrono::Utc::now().to_rfc3339(),
                    "observedGeneration": 0,
                }],
            }
        })),
    }
}
