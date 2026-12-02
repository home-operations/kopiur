use super::*;

// --- naming -----------------------------------------------------------------

#[test]
fn child_names_are_deterministic_legible_and_injective() {
    let a = fanout_child_name("nightly-20260805020000", "billing", "billing", "pgdata");
    let b = fanout_child_name("nightly-20260805020000", "billing", "billing", "pgdata");
    assert_eq!(a, b, "must be deterministic — it is the idempotency key");
    assert!(a.contains("-pvc-pgdata-"), "human-legible: {a}");

    let other = fanout_child_name("nightly-20260805020000", "billing", "billing", "assets");
    assert_ne!(a, other);
}

#[test]
fn two_slots_of_the_same_schedule_and_pvc_never_collide() {
    // The clip budget eats `base` first, and `base` carries the slot stamp — so
    // a tag hashing only the PVC leaves two runs with byte-identical names. The
    // schedule force-SSAs and only skips *terminating* twins, so the second fire
    // would re-apply onto the already-Succeeded first Snapshot, `run_decision`
    // would say SucceededSteadyState, and no mover Job would ever launch: a
    // whole backup slot vanishing with no error anywhere.
    let long_schedule = "nightly-database-backups";
    let a = fanout_child_name(
        &format!("{long_schedule}-20260805020000"),
        "db",
        "db",
        "postgres-data-vol",
    );
    let b = fanout_child_name(
        &format!("{long_schedule}-20260805140000"),
        "db",
        "db",
        "postgres-data-vol",
    );
    assert!(a.len() <= 63 && b.len() <= 63);
    assert_ne!(
        a, b,
        "two slots must produce distinct names even when the stamp is clipped"
    );
}

#[test]
fn a_cross_namespace_pvc_gets_the_namespace_in_its_slug() {
    let same = fanout_child_name("n-1", "billing", "billing", "data");
    let other = fanout_child_name("n-1", "billing", "web", "data");
    assert_ne!(same, other, "same PVC name in two namespaces must differ");
    assert!(other.contains("web-data"), "got: {other}");
}

#[test]
fn child_names_never_exceed_the_63_char_job_label_cap() {
    // >63 silently breaks staged-PVC teardown: `cleanup_staged_source` finds the
    // mover pods by the `batch.kubernetes.io/job-name` LABEL VALUE, and
    // Kubernetes caps a label value at 63 bytes.
    let long_base = "a".repeat(200);
    let long_pvc = "b".repeat(200);
    let n = fanout_child_name(&long_base, "ns", "other-namespace-that-is-long", &long_pvc);
    assert!(n.len() <= 63, "len {} for {n}", n.len());
    assert!(
        !n.starts_with('-') && !n.ends_with('-'),
        "not DNS-1123: {n}"
    );
    // The hash survives clipping, so two long names still differ.
    let m = fanout_child_name(
        &long_base,
        "ns",
        "other-namespace-that-is-long",
        "c".repeat(200).as_str(),
    );
    assert_ne!(n, m, "the injectivity tag must never be clipped");
}

#[test]
fn child_names_cannot_collide_with_the_unfanned_schemes() {
    // Every un-fanned name ends in a dash-free 14-digit slot stamp; a fanned
    // name's tail after `-pvc-` always contains a `-`.
    let n = fanout_child_name("sched-20260805020000", "ns", "ns", "data");
    let tail = n.rsplit_once("-pvc-").expect("marker present").1;
    assert!(
        tail.contains('-'),
        "tail {tail} must not look like a slot stamp"
    );
}

#[test]
fn a_pvc_name_with_illegal_characters_is_sanitized() {
    let n = fanout_child_name("base", "ns", "ns", "Data_Vol.1");
    assert!(
        n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
        "not DNS-1123: {n}"
    );
}

// --- populate_job_name ------------------------------------------------------

#[test]
fn populate_job_name_is_capped_and_injective_per_claimant() {
    // The Job name becomes a `batch.kubernetes.io/job-name` LABEL value, capped
    // at 63 bytes by Kubernetes; a longer one silently breaks pod lookup.
    let long = "r".repeat(253);
    let n = populate_job_name(&long, "uid-a");
    assert!(n.len() <= 63, "{} chars: {n}", n.len());
    assert!(n.contains("-populate-"));

    // Injectivity is what makes N claimants of ONE Restore produce N Jobs — the
    // pre-#443 bare `<restore>-populate` is exactly why only one could be filled.
    let mut seen = std::collections::BTreeSet::new();
    for i in 0..64 {
        let uid = format!("2f0b9a{i}-c0de-4b1a-9f00-000000000000");
        let name = populate_job_name("restore-pg", &uid);
        assert!(name.len() <= 63);
        assert!(seen.insert(name), "collision at {i}");
    }
    // A re-created claim (new uid) gets a FRESH Job rather than adopting the dead
    // claim's.
    assert_ne!(
        populate_job_name("restore-pg", "uid-a"),
        populate_job_name("restore-pg", "uid-b")
    );
    // …and two different Restores never share one.
    assert_ne!(
        populate_job_name("restore-pg", "uid-a"),
        populate_job_name("restore-redis", "uid-a")
    );
    // A clip must not leave a trailing dash before the marker.
    let dashy = format!("{}-", "r".repeat(60));
    assert!(!populate_job_name(&dashy, "uid").contains("--populate-"));
}

#[test]
fn fanout_tags_use_the_shared_pinned_short_hash() {
    // The tag is `crate::naming::short_hash` (formerly a private `fnv8` copy):
    // pin a literal so a hash change can never rename live Jobs/Snapshots.
    assert_eq!(crate::naming::short_hash("uid-a"), "215ee3d3");
    assert_eq!(
        populate_job_name("restore-pg", "uid-a"),
        "restore-pg-populate-215ee3d3"
    );
}

#[test]
fn multibyte_name_at_the_cut_boundary_clips_on_a_char_boundary() {
    // group_name: room = 63 - "-grp" - 8 hex - '-' = 50 bytes of base. Put a
    // 2-byte 'é' at bytes 49..51 so the 50-byte cut lands mid-codepoint; the
    // clip must back off to byte 49 rather than split (or panic on) the char.
    let base = format!("{}é-tail", "x".repeat(49));
    let tag = short_hash("ns#0");
    assert_eq!(
        group_name(&base, "ns", 0, None),
        format!("{}-{tag}-grp", "x".repeat(49))
    );

    // populate_job_name: keep = 63 - "-populate-" - 8 hex = 45. 'é' at 44..46.
    let restore = format!("{}é-more", "r".repeat(44));
    let n = populate_job_name(&restore, "uid-1");
    assert_eq!(
        n,
        format!("{}-populate-{}", "r".repeat(44), short_hash("uid-1"))
    );
    assert!(n.len() <= MAX_CHILD_NAME);
}
