//! `kopiur_snapshot_verify_waiting_for_slot` (#892): policies whose due
//! verification waits behind a repository's verify cap.

use kube::ResourceExt;
use opentelemetry::KeyValue;
use opentelemetry::metrics::Meter;

use kopiur_api::SnapshotPolicy;

use super::ResourceStores;

// Policies with a verification queued behind a FULL repository verify cap
// (`spec.concurrency.maxConcurrentVerifyJobs`): `VerificationQueued=True`.
// The verification sibling of `kopiur_snapshot_waiting_for_slot`, and a
// separate series for the same reason that one is separate from
// `kopiur_snapshot_gated`: a full cap is the cap doing its job, not a fault.
//
// Observable, so the series vanishes once the policy heals or is deleted,
// rather than lingering at 0 per policy ever queued (#172/#175).
pub(super) fn register_verify_waiting_for_slot(m: &Meter, stores: &ResourceStores) {
    let policies = stores.policies.clone();
    let _ = m
        .i64_observable_gauge("kopiur_snapshot_verify_waiting_for_slot")
        .with_description(
            "1 for each SnapshotPolicy with a due verification waiting for a slot under its \
             repository's maxConcurrentVerifyJobs (VerificationQueued=True), by namespace and \
             name. `count` is how many policies are waiting.",
        )
        .with_callback(move |o| {
            for p in policies.state() {
                if verify_waiting_for_slot(&p) {
                    o.observe(
                        1,
                        &[
                            KeyValue::new("namespace", p.namespace().unwrap_or_default()),
                            KeyValue::new("name", p.name_any()),
                        ],
                    );
                }
            }
        })
        .build();
}

/// Whether a policy currently reports a verification queued behind its
/// repository's verify cap: `VerificationQueued=True` on a policy that is not
/// suspended. A suspended policy waits for nothing; its next reconcile heals
/// the condition, and excluding it here keeps the gauge right in between.
/// Pure so the counting rule is unit-tested off-OTel.
pub(in crate::metrics) fn verify_waiting_for_slot(p: &SnapshotPolicy) -> bool {
    !p.spec.suspend
        && p.status.as_ref().is_some_and(|st| {
            st.conditions.iter().any(|c| {
                c.type_ == crate::consts::VERIFICATION_QUEUED_CONDITION && c.status == "True"
            })
        })
}
