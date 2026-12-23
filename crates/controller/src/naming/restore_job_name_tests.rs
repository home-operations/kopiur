//! #887: a `Restore`'s mover Job name is bounded, with the pre-#887 name kept
//! as a lookup for an in-flight Job.

use super::restore_job_names;
use kopiur_api::consts::JOB_NAME_MAX;

#[test]
fn restore_job_name_deterministic_and_bounded() {
    for len in [1usize, 56, 57, 58, 63, 64, 67, 253] {
        let restore = "r".repeat(len);
        let (current, legacy) = restore_job_names(&restore);
        assert!(
            current.len() <= JOB_NAME_MAX,
            "len {len}: {current} is {} chars",
            current.len()
        );
        assert_eq!(
            (current.clone(), legacy.clone()),
            restore_job_names(&restore),
            "len {len}: deterministic across reconciles"
        );
        match len {
            // Fits: the Job keeps the Restore's own name, no extra lookup.
            0..=57 => {
                assert_eq!(current, restore, "len {len}");
                assert_eq!(legacy, None, "len {len}");
            }
            // 58–63: the old Job name was valid (no `-pgt-0` on <1.37), so an
            // in-flight Job may carry it and must be adopted.
            58..=63 => assert_eq!(legacy.as_deref(), Some(restore.as_str()), "len {len}"),
            // 64+: Kubernetes rejected the old name; nothing to adopt.
            _ => assert_eq!(legacy, None, "len {len}"),
        }
    }
}

#[test]
fn two_long_restores_sharing_a_head_get_distinct_jobs() {
    let a = format!("{}-a", "r".repeat(65));
    let b = format!("{}-b", "r".repeat(65));
    assert_ne!(restore_job_names(&a).0, restore_job_names(&b).0);
}

#[test]
fn the_reporters_67_char_default_name_now_fits() {
    let name = "restore-primary-to-r2-copy-708106a99fb1e68b-88a67726-20261221120000";
    assert_eq!(name.len(), 67);
    let (current, legacy) = restore_job_names(name);
    assert!(current.len() <= JOB_NAME_MAX, "{current}");
    assert_eq!(legacy, None);
}

#[test]
fn job_names_is_the_derivation_every_legacy_lookup_used_inline() {
    // #887 review: pin, discovery, restore and the snapshot capture lookup all
    // go through `job_names`; it must equal the pair they used to spell out.
    use super::{capped_job_name, job_names, legacy_job_name};
    for len in [1usize, 57, 58, 63, 64, 100] {
        let full = "n".repeat(len);
        let current = capped_job_name(&full);
        let legacy = legacy_job_name(&full, &current);
        assert_eq!(job_names(&full), (current, legacy), "len {len}");
    }
}
