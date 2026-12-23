use super::*;

// These literals name live cluster objects: an accidental algorithm change
// would rename (and leak) them on upgrade. Never "fix" a pinned value.

#[test]
fn fnv1a_vectors_are_stable() {
    assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    assert_eq!(wide_hash(""), "cbf29ce484222325");
    assert_eq!(short_hash(""), "84222325");
    assert_eq!(short_hash("postgres-data"), "5a5d7a49");
}

#[test]
fn streaming_hasher_matches_one_shot_over_concatenation() {
    let mut h = Fnv1a::new();
    h.write(b"seed").write(&42i64.to_le_bytes());
    let mut joined = b"seed".to_vec();
    joined.extend_from_slice(&42i64.to_le_bytes());
    assert_eq!(h.finish(), fnv1a(&joined));
    assert_eq!(Fnv1a::default().finish(), fnv1a(b""));
}

#[test]
fn wide_hash_ends_with_short_hash() {
    for s in ["", "abc", "Repository/backups/nas"] {
        assert!(wide_hash(s).ends_with(&short_hash(s)), "{s}");
    }
}

#[test]
fn capped_name_passes_short_names_through_and_pins_long_ones() {
    assert_eq!(capped_name("app-nightly-delete"), "app-nightly-delete");
    let seventy = "a".repeat(70);
    let capped = capped_name(&seventy);
    assert_eq!(capped.len(), 63);
    assert_eq!(
        capped,
        format!("{}-{}", "a".repeat(46), wide_hash(&seventy))
    );
    let long_a = format!("{}-snap-a-delete", "n".repeat(80));
    assert!(capped_name(&long_a).ends_with("-78b92bff1e6d5c26"));
}

#[test]
fn capped_name_trims_a_trailing_dash_before_the_hash() {
    let full = format!("{}-{}", "a".repeat(45), "b".repeat(30));
    assert_eq!(&capped_name(&full)[..46], &format!("{}-", "a".repeat(45)));
    assert!(!capped_name(&full).contains("--"));
}

// --- #887: bounded default CR names and label values -------------------------

/// The reporter's exact snapshot name (a `SnapshotReplication` copy).
const REPORTER_SNAPSHOT: &str = "primary-to-r2-copy-708106a99fb1e68b-88a67726";

#[test]
fn bounded_default_name_passes_a_name_that_fits_through_byte_identical() {
    assert_eq!(
        bounded_default_name("restore-", "snap1", "20260611030012"),
        "restore-snap1-20260611030012"
    );
    assert_eq!(
        bounded_default_name("", "nightly", "manual-20260611030012"),
        "nightly-manual-20260611030012"
    );
}

#[test]
fn bounded_default_name_caps_the_reporters_name_at_the_job_budget() {
    let stamp = "20261221120000";
    let name = bounded_default_name("restore-", REPORTER_SNAPSHOT, stamp);
    assert!(
        name.len() <= crate::consts::JOB_NAME_MAX,
        "{name} is {} chars",
        name.len()
    );
    // The timestamp is kept whole and the prefix is kept, so the name still
    // reads as "a restore of <source> at <time>".
    assert!(name.starts_with("restore-primary-to-r2-copy-"), "{name}");
    assert!(name.ends_with(&format!("-{stamp}")), "{name}");
    // The hash disambiguates two long sources sharing a truncated head.
    assert!(name.contains(&short_hash(REPORTER_SNAPSHOT)), "{name}");
    // Deterministic.
    assert_eq!(
        name,
        bounded_default_name("restore-", REPORTER_SNAPSHOT, stamp)
    );
    // A valid DNS label: no `--`, never ends with a `-`.
    assert!(!name.contains("--"), "{name}");
}

#[test]
fn bounded_default_name_keeps_two_long_sources_with_a_common_head_apart() {
    let a = format!("{}-a", "x".repeat(60));
    let b = format!("{}-b", "x".repeat(60));
    let stamp = "20261221120000";
    assert_ne!(
        bounded_default_name("restore-", &a, stamp),
        bounded_default_name("restore-", &b, stamp)
    );
}

#[test]
fn bounded_default_name_is_at_most_the_budget_for_every_length() {
    for len in [1usize, 20, 34, 35, 36, 44, 63, 64, 100, 253] {
        let token = "t".repeat(len);
        for (prefix, stamp) in [
            ("restore-", "20261221120000"),
            ("", "manual-20261221120000"),
        ] {
            let name = bounded_default_name(prefix, &token, stamp);
            assert!(
                name.len() <= crate::consts::JOB_NAME_MAX,
                "len {len}: {name} is {} chars",
                name.len()
            );
            assert!(name.ends_with(stamp), "{name}");
        }
    }
}

#[test]
fn label_value_is_the_identity_up_to_63_and_capped_beyond() {
    for len in [1usize, 57, 62, 63] {
        let name = "n".repeat(len);
        assert_eq!(label_value(&name), name, "len {len}");
    }
    for len in [64usize, 100, 253] {
        let name = "n".repeat(len);
        let v = label_value(&name);
        assert!(v.len() <= 63, "len {len}: {v}");
        assert_eq!(v, capped_name(&name));
    }
}

#[test]
fn name_label_selector_selects_the_label_value() {
    assert_eq!(name_label_selector("k/owner", "pg"), "k/owner=pg");
    let long = "n".repeat(100);
    assert_eq!(
        name_label_selector("k/owner", &long),
        format!("k/owner={}", label_value(&long))
    );
}

// --- the two shared bounding schemes ------------------------------------------

#[test]
fn bounded_name_keeps_the_whole_suffix_and_hashes_the_stem() {
    assert_eq!(bounded_name("nas", "-kopia-ui", 63), "nas-kopia-ui");
    let stem = "s".repeat(80);
    let n = bounded_name(&stem, "-kopia-ui-auth", 63);
    assert_eq!(n.len(), 63, "{n}");
    assert!(
        n.ends_with(&format!("-{}-kopia-ui-auth", short_hash(&stem))),
        "{n}"
    );
    assert_eq!(
        n,
        bounded_name(&stem, "-kopia-ui-auth", 63),
        "deterministic"
    );
}

#[test]
fn bounded_name_drops_a_dot_seam_but_keeps_a_dash() {
    // max 21 = a 10-char head + "-" + 8 hex + "-x": the cut lands right
    // after the separator. After a `.` it would leave `x.-<hash>`, never a
    // valid name.
    let dotted = format!("{}.{}", "a".repeat(9), "b".repeat(60));
    let n = bounded_name(&dotted, "-x", 21);
    assert!(!n.contains(".-"), "{n}");
    assert!(n.starts_with("aaaaaaaaa-"), "{n}");
    // A `-` before the hash is valid (`--`) and is a lookup key elsewhere.
    let dashed = format!("{}-{}", "a".repeat(9), "b".repeat(60));
    assert!(bounded_name(&dashed, "-x", 21).starts_with("aaaaaaaaa--"));
}

#[test]
fn bounded_name_with_no_room_for_a_head_is_hash_and_suffix() {
    let suffix = "-".to_string() + &"x".repeat(20);
    assert_eq!(
        bounded_name("stem-too-long", &suffix, 25),
        format!("{}{suffix}", short_hash("stem-too-long"))
    );
}

#[test]
fn capped_name_is_the_wide_hash_scheme_at_63() {
    for len in [10usize, 63, 64, 100] {
        let s = "c".repeat(len);
        assert_eq!(capped_name(&s), capped_with_wide_hash(&s, 63, &['-']));
    }
}

/// Every value `label_value` had to hash has the hashed shape (so a reader
/// that searches only on that shape never misses one), and an ordinary name
/// does not (so it never searches for nothing).
#[test]
fn the_hashed_label_shape_covers_every_hashed_value_and_no_ordinary_name() {
    for long in [
        "p".repeat(64),
        "p".repeat(100),
        "p".repeat(253),
        // The 46-character head ends in dashes, which the cap trims: the
        // value is then shorter than 63 and must still be recognized.
        format!("{}{}", "a".repeat(40), "-".repeat(40)),
    ] {
        let value = label_value(&long);
        assert!(value.len() <= 63, "{value}");
        assert!(has_hashed_label_shape(&value), "{value}");
    }
    for plain in [
        "",
        "nas",
        "postgres-daily",
        // 16 hex with nothing before the dash is not a head plus a hash.
        "-0123456789abcdef",
        "0123456789abcdef",
        // Not hex, upper-case hex, and one digit short.
        "policy-0123456789abcdeg",
        "policy-0123456789ABCDEF",
        "policy-0123456789abcde",
    ] {
        assert!(!has_hashed_label_shape(plain), "{plain:?}");
    }
    // A name may happen to have the shape; the predicate cannot tell, which is
    // why a reader tries the value as a name first.
    assert!(has_hashed_label_shape("policy-0123456789abcdef"));
    // Over the label limit: no label value at all.
    assert!(!has_hashed_label_shape(&format!(
        "{}-0123456789abcdef",
        "p".repeat(60)
    )));
}
