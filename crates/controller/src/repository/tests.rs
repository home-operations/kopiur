use std::collections::BTreeMap;

use chrono::Utc;
use kopiur_api::common::ForeignSnapshots;
use kopiur_kopia::{SnapshotListEntry, SnapshotSource, SnapshotStats};

use super::bootstrap::{
    bootstrap_credential_annotation, bootstrap_generation_annotation,
    bootstrap_reinit_ack_annotation, catalog_window_override, stale_bootstrap_job,
    valid_reinit_ack,
};
use super::*;

/// The stale-terminal-Job recycle gate: a spec edit must re-bootstrap even
/// a terminally-`Failed` repository at once (not after the failed Job's
/// TTL), while a Job stamped with the LIVE generation — the replacement
/// launch itself — must always be consumed, success or failure, so a
/// persistently-broken spec still parks `Failed` instead of livelocking.
#[test]
fn stale_bootstrap_job_recycles_only_older_generations() {
    // Old-generation terminal Job + edited spec ⇒ stale, recycle.
    assert!(stale_bootstrap_job(Some("2"), Some(3), None, None));
    // The replacement Job (stamped with the live generation) is never
    // stale — its failure result must reach finalize and park `Failed`.
    assert!(!stale_bootstrap_job(Some("3"), Some(3), None, None));
    // Pre-annotation Job (operator upgrade window): provenance unreadable,
    // fall through to the existing consume path.
    assert!(!stale_bootstrap_job(None, Some(3), None, None));
    // No live generation (never set by the apiserver in practice): inert.
    assert!(!stale_bootstrap_job(Some("2"), None, None, None));
    // Garbage stamp: controller-written annotation was rewritten; a fresh
    // bootstrap is the safe read.
    assert!(stale_bootstrap_job(
        Some("not-a-number"),
        Some(3),
        None,
        None
    ));
}

/// #435: an `allow-reinitialize` ack bumps no generation, so the ack stamp
/// is the only thing that can recycle a terminal "reinitialize blocked" Job
/// promptly instead of at the kube TTL.
#[test]
fn stale_bootstrap_job_recycles_on_a_newly_applied_reinitialize_ack() {
    // The Job that reported the block was launched with no ack; the user has
    // now applied one ⇒ stale, recycle and relaunch as a real create.
    assert!(stale_bootstrap_job(Some("3"), Some(3), None, Some("U1")));
    // The Job launched WITH that ack is the ack'd run itself — never stale,
    // or the run would be recycled before its result could be consumed.
    assert!(!stale_bootstrap_job(
        Some("3"),
        Some(3),
        Some("U1"),
        Some("U1")
    ));
    // A second, different ack (the pin rotated and the user acked again)
    // recycles the Job launched for the previous one.
    assert!(stale_bootstrap_job(
        Some("3"),
        Some(3),
        Some("U1"),
        Some("U2")
    ));

    // THE `is_some()` GUARD. Right after a successful ack'd re-initialize the
    // pin is U2, so the still-applied `U1` annotation is no longer valid and
    // `live_ack` is `None` — while the GOOD Job is still stamped `U1`. A bare
    // `live != stamped` would recycle that Job and throw away the catalog
    // listing nothing has consumed yet.
    assert!(!stale_bootstrap_job(Some("3"), Some(3), Some("U1"), None));
    // ...and the generation half still decides when there is no live ack.
    assert!(stale_bootstrap_job(Some("2"), Some(3), Some("U1"), None));
}

/// #435: only an `Allowed { via_reinit_ack: true }` gate yields a stampable
/// ack — everything else, including an ordinary first bootstrap, must stamp
/// nothing so ordinary Jobs stay byte-identical to pre-#435.
#[test]
fn valid_reinit_ack_is_only_the_acked_gate() {
    use health::CreateGate::*;
    assert_eq!(
        valid_reinit_ack(
            Allowed {
                via_reinit_ack: true
            },
            Some("U1")
        ),
        Some("U1")
    );
    assert_eq!(
        valid_reinit_ack(
            Allowed {
                via_reinit_ack: false
            },
            Some("U1")
        ),
        None
    );
    assert_eq!(valid_reinit_ack(PinnedOnceReady, Some("U1")), None);
    assert_eq!(
        valid_reinit_ack(DisabledBySpec { also_pinned: true }, Some("U1")),
        None
    );

    let stamped = bootstrap_reinit_ack_annotation(Some("U1"));
    assert_eq!(
        stamped.get(crate::consts::BOOTSTRAP_REINIT_ACK_ANNOTATION),
        Some(&"U1".to_string())
    );
    assert!(bootstrap_reinit_ack_annotation(None).is_empty());
}

/// #380: a `spec.seed` edit while a seeding Job is in flight. The running
/// Job is NOT killed — it finishes, and its result is discarded as stale by
/// the existing generation machinery, so the next pass launches a fresh
/// seed for the live spec. The seed-attempt marker survives, so that fresh
/// launch RESUMES rather than reporting the AlreadyInitialized no-op over
/// whatever the interrupted attempt left at the backend.
#[test]
fn editing_spec_seed_mid_flight_discards_the_in_flight_result_as_stale() {
    // The Job was stamped with the pre-edit generation; the edit bumped it.
    assert!(stale_bootstrap_job(Some("4"), Some(5), None, None));
    // Its replacement (stamped with the live generation) is consumed
    // normally — success or failure — so a persistently-broken seed spec
    // still surfaces instead of livelocking.
    assert!(!stale_bootstrap_job(Some("5"), Some(5), None, None));
    // And the marker is what makes the relaunch a RESUME.
    let marker = kopiur_api::seed::SeedStatus {
        started_at: Some("2026-08-17T00:00:00Z".into()),
        ..Default::default()
    };
    assert!(kopiur_api::seed::seed_resume(true, Some(&marker)));
}

#[test]
fn bootstrap_generation_annotation_stamps_the_launch_generation() {
    let a = bootstrap_generation_annotation(Some(7));
    assert_eq!(
        a.get(crate::consts::BOOTSTRAP_GENERATION_ANNOTATION)
            .map(String::as_str),
        Some("7")
    );
    assert!(bootstrap_generation_annotation(None).is_empty());
}

/// #798: the launch stamps the password Secret revision on the Job, and a
/// finished Job gives exactly that revision back — nothing when the launch
/// had none, or when the Job predates the stamp.
#[test]
fn the_credential_version_round_trips_through_the_bootstrap_job() {
    let stamped = bootstrap_credential_annotation(Some("8841"));
    assert_eq!(
        stamped
            .get(crate::consts::BOOTSTRAP_CREDENTIAL_VERSION_ANNOTATION)
            .map(String::as_str),
        Some("8841")
    );
    assert_eq!(
        io::bootstrap_job_credential_version(Some(&stamped)),
        Some("8841")
    );

    assert!(bootstrap_credential_annotation(None).is_empty());
    assert!(bootstrap_credential_annotation(Some("")).is_empty());

    // A Job launched before the stamp existed carries only the others.
    let old_job = bootstrap_generation_annotation(Some(7));
    assert_eq!(io::bootstrap_job_credential_version(Some(&old_job)), None);
    assert_eq!(io::bootstrap_job_credential_version(None), None);
    let empty = BTreeMap::from([(
        crate::consts::BOOTSTRAP_CREDENTIAL_VERSION_ANNOTATION.to_string(),
        String::new(),
    )]);
    assert_eq!(io::bootstrap_job_credential_version(Some(&empty)), None);
}

fn entry(id: &str) -> SnapshotListEntry {
    SnapshotListEntry {
        id: id.into(),
        source: SnapshotSource {
            host: "h".into(),
            user_name: "u".into(),
            path: "/p".into(),
        },
        description: String::new(),
        start_time: Utc::now(),
        end_time: Utc::now(),
        stats: SnapshotStats::default(),
        root_entry: None,
        retention_reason: vec![],
        tags: Default::default(),
        incomplete: None,
    }
}

fn entry_sized(id: &str, path: &str, end: chrono::DateTime<Utc>, size: u64) -> SnapshotListEntry {
    let mut e = entry(id);
    e.source.path = path.into();
    e.end_time = end;
    e.stats.total_size = size;
    e
}

#[test]
fn logical_bytes_sums_newest_snapshot_per_source() {
    let t0 = Utc::now();
    let t1 = t0 + chrono::Duration::seconds(10);
    let listing = vec![
        // Source /a: older 100, newer 150 → counts 150 (not 250).
        entry_sized("a-old", "/a", t0, 100),
        entry_sized("a-new", "/a", t1, 150),
        // Source /b: single snapshot 40.
        entry_sized("b", "/b", t0, 40),
    ];
    assert_eq!(logical_bytes_under_management(&listing), 190);
    assert_eq!(logical_bytes_under_management(&[]), 0);
}

#[test]
fn catalog_window_override_only_ever_shrinks_the_window() {
    let ann = |v: &str| {
        std::collections::BTreeMap::from([(
            crate::consts::INTERNAL_CATALOG_WINDOW_ANNOTATION.to_string(),
            v.to_string(),
        )])
    };
    assert_eq!(catalog_window_override(&ann("2")), Some(2));
    assert_eq!(catalog_window_override(&ann(" 7 ")), Some(7));
    let max = kopiur_mover::bootstrap::MAX_RETURNED_SNAPSHOTS.to_string();
    assert_eq!(catalog_window_override(&ann(&max)), Some(1000));
    for bad in ["0", "1001", "99999999", "-3", "two", ""] {
        assert_eq!(catalog_window_override(&ann(bad)), None, "{bad:?}");
    }
    assert_eq!(catalog_window_override(&Default::default()), None);
}

pub(crate) mod fixtures;
mod golden;
