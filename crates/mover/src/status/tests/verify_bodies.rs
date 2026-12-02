//! Verify status bodies: single-repo flat vs the #368 entry-keyed form.

use super::*;

// --- §4 verify status bodies (single-repo flat vs #368 entry-keyed) -------

#[test]
fn verify_ok_body_single_repo_stays_flat_and_byte_identical() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-08-01T00:00:00+00:00")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let body = verify_ok_body("quick", None, &now);
    assert_eq!(body["status"]["lastVerified"], "2026-08-01T00:00:00+00:00");
    assert_eq!(body["status"]["conditions"][0]["type"], "Verified");
    assert_eq!(body["status"]["conditions"][0]["status"], "True");
    assert!(
        body["status"].get("verificationStamps").is_none(),
        "single-repo must never write the multi-repo stamp map"
    );
}

#[test]
fn verify_ok_body_multi_repo_writes_only_its_own_stamp_key() {
    let now = chrono::Utc::now();
    let body = verify_ok_body("deep", Some("Repository/backups/nas"), &now);
    let stamps = &body["status"]["verificationStamps"];
    assert!(stamps["Repository/backups/nas"].is_string());
    assert!(
        body["status"].get("lastVerified").is_none(),
        "multi-repo flat lastVerified is the controller's MIN, never a mover write"
    );
    assert!(
        body["status"].get("conditions").is_none(),
        "the conditions array is replace-on-merge; concurrent per-repo \
             writers must not touch it"
    );
}

#[test]
fn verify_ok_body_writes_the_member_keyed_stamp_for_a_fanned_out_policy() {
    // #456: a `pvcSelector` policy verifies one cell per matched PVC. A
    // single-repository fan-out's key has an EMPTY repository segment
    // (`#<member6>`), and a multi-repo fan-out carries both dimensions.
    let now = chrono::Utc::now();
    for key in ["#a1b2c3", "Repository/backups/nas#a1b2c3"] {
        let body = verify_ok_body("deep", Some(key), &now);
        assert!(
            body["status"]["verificationStamps"][key].is_string(),
            "the member-keyed stamp must be the ONLY thing written: {body}"
        );
        assert!(
            body["status"].get("lastVerified").is_none(),
            "the flat field is the controller's MIN over every (repo x member) cell, \
                 never a mover write — a fanned-out member that stamped it would claim the \
                 whole policy was verified"
        );
        assert!(body["status"].get("conditions").is_none());
    }
    // Sibling members of ONE repository write DISJOINT keys, which is what
    // makes the RFC 7396 map-key merge clobber-free for them too.
    let a = verify_ok_body("quick", Some("#aaaaaa"), &now);
    let b = verify_ok_body("quick", Some("#bbbbbb"), &now);
    assert!(a["status"]["verificationStamps"]["#bbbbbb"].is_null());
    assert!(b["status"]["verificationStamps"]["#aaaaaa"].is_null());
}

#[test]
fn verify_failed_body_is_written_only_by_the_run_that_owns_the_conditions_array() {
    // The classic flat flow: ONE verify mover per policy, so it owns the
    // array and reports the failure — byte-identical to every prior
    // operator.
    let flat = verify_failed_body(None, "deep verify found no snapshot")
        .expect("the flat flow reports Verified=False");
    assert_eq!(flat["status"]["conditions"][0]["type"], "Verified");
    assert_eq!(flat["status"]["conditions"][0]["status"], "False");
    assert_eq!(
        flat["status"]["conditions"][0]["reason"],
        "VerificationFailed"
    );
    // Every KEYED shape — #368's per-repository dimension, #456's
    // per-member dimension, or both — writes nothing. N of these run
    // CONCURRENTLY on one policy, and a merge-patched `conditions` array
    // replaces the array wholesale, so each one would erase its siblings'
    // rows and the controller's own. `verify_ok_body` already omits the
    // array for exactly this reason (asserted just above); the failure path
    // must agree or the fan-out reintroduced the clobber.
    for key in [
        "Repository/backups/nas",
        "#a1b2c3",
        "Repository/backups/nas#a1b2c3",
    ] {
        assert!(
            verify_failed_body(Some(key), "boom").is_none(),
            "a fan-out cell must not write the replace-on-merge conditions array: {key}"
        );
    }
}

/// The concrete damage the keyed arm avoids: with N members failing, a bare
/// `conditions` array from each mover REPLACES what the controller wrote,
/// so the policy's `Ready` row disappears on a merge patch.
#[test]
fn a_fanned_out_failure_cannot_erase_the_controllers_ready_row() {
    fn merge(target: &mut serde_json::Value, patch: &serde_json::Value) {
        // RFC 7396: object keys merge, arrays are REPLACED.
        match (target.as_object_mut(), patch.as_object()) {
            (Some(t), Some(p)) => {
                for (k, v) in p {
                    match (
                        v.is_null(),
                        v.is_object() && t.get(k).is_some_and(|c| c.is_object()),
                    ) {
                        (true, _) => {
                            t.remove(k);
                        }
                        (false, true) => {
                            merge(t.get_mut(k).expect("checked present just above"), v)
                        }
                        (false, false) => {
                            t.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
            _ => *target = patch.clone(),
        }
    }
    // What the controller wrote this reconcile.
    let mut stored = serde_json::json!({
        "status": { "conditions": [{ "type": "Ready", "status": "True" }] }
    });
    // Two sibling members of one fanned-out policy both fail.
    for key in ["#aaaaaa", "#bbbbbb"] {
        if let Some(body) = verify_failed_body(Some(key), "boom") {
            merge(&mut stored, &body);
        }
    }
    assert_eq!(
        stored["status"]["conditions"][0]["type"], "Ready",
        "the controller's Ready row must survive N concurrent member failures: {stored}"
    );
    assert_eq!(
        stored["status"]["conditions"].as_array().map(Vec::len),
        Some(1)
    );
}

/// THE race the entry-keyed design exists for: two per-repo verify movers
/// finish concurrently and both merge-patch the policy status. A JSON merge
/// patch (RFC 7396) merges OBJECT keys but replaces ARRAYS wholesale, so
/// stamping a Vec would lose whichever repo patched first; the map keeps
/// both. Simulated with a real RFC 7396 apply in either order.
#[test]
fn concurrent_per_repo_stamps_both_survive_merge_patching() {
    fn merge(target: &mut serde_json::Value, patch: &serde_json::Value) {
        // RFC 7396.
        if let (Some(t), Some(p)) = (target.as_object_mut(), patch.as_object()) {
            for (k, v) in p {
                if v.is_null() {
                    t.remove(k);
                } else if v.is_object() && t.get(k).is_some_and(|c| c.is_object()) {
                    merge(t.get_mut(k).unwrap(), v);
                } else {
                    t.insert(k.clone(), v.clone());
                }
            }
        } else {
            *target = patch.clone();
        }
    }
    let now = chrono::Utc::now();
    let a = verify_ok_body("quick", Some("Repository/backups/nas"), &now);
    let b = verify_ok_body("deep", Some("ClusterRepository/offsite"), &now);
    for (first, second) in [(&a, &b), (&b, &a)] {
        let mut status = serde_json::json!({});
        merge(&mut status, first);
        merge(&mut status, second);
        let stamps = &status["status"]["verificationStamps"];
        assert!(
            stamps["Repository/backups/nas"].is_string()
                && stamps["ClusterRepository/offsite"].is_string(),
            "both concurrent stamps must survive in either order: {status}"
        );
    }
}
