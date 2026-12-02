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
