use super::*;

fn ids(n: usize) -> Vec<String> {
    // Kopia manifest ids are 16 random bytes, hex — mimic the shape.
    (0..n)
        .map(|i| {
            format!(
                "{:032x}",
                (i as u128).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835)
            )
        })
        .collect()
}

fn built(n: usize, salt: u64, budget: usize) -> (Vec<String>, SnapshotIdDigest) {
    let v = ids(n);
    let d = SnapshotIdDigest::build(v.iter().map(String::as_str), salt, budget)
        .expect("fits the budget");
    (v, d)
}

#[test]
fn every_listed_id_is_contained() {
    let (v, d) = built(5_000, 7, DIGEST_BUDGET_BYTES);
    let dec = d.decode().expect("decodes");
    assert_eq!(dec.len(), 5_000);
    assert!(
        v.iter().all(|id| dec.contains(id)),
        "no false negatives, ever"
    );
}

#[test]
fn unlisted_ids_are_absent_at_full_width() {
    let (v, d) = built(5_000, 7, DIGEST_BUDGET_BYTES);
    assert_eq!(d.width, 8);
    let dec = d.decode().unwrap();
    let others: Vec<String> = (0..5_000).map(|i| format!("{i:032x}-gone")).collect();
    assert!(others.iter().all(|id| !v.contains(id)));
    assert_eq!(others.iter().filter(|id| dec.contains(id)).count(), 0);
}

#[test]
fn empty_digest_contains_nothing() {
    let d = SnapshotIdDigest::build(std::iter::empty(), 1, DIGEST_BUDGET_BYTES).unwrap();
    assert_eq!(d.count, 0);
    let dec = d.decode().unwrap();
    assert!(dec.is_empty());
    assert!(!dec.contains("6aa8bb06201863273b08f37977182fbd"));
}

#[test]
fn width_narrows_to_fit_the_budget_then_gives_up() {
    let n = 1_000;
    assert_eq!(built(n, 1, encoded_len(n, 8)).1.width, 8);
    assert_eq!(built(n, 1, encoded_len(n, 8) - 1).1.width, 6);
    assert_eq!(built(n, 1, encoded_len(n, 6) - 1).1.width, 4);
    let v = ids(n);
    assert!(
        SnapshotIdDigest::build(v.iter().map(String::as_str), 1, encoded_len(n, 4) - 1).is_none(),
        "below the narrowest width the digest is omitted, never lossy"
    );
}

#[test]
fn the_budget_holds_the_documented_ceilings() {
    assert!(encoded_len(43_000, 8) <= DIGEST_BUDGET_BYTES);
    assert!(encoded_len(86_000, 4) <= DIGEST_BUDGET_BYTES);
    assert!(encoded_len(90_000, 4) > DIGEST_BUDGET_BYTES);
}

#[test]
fn narrow_width_keeps_every_member_and_count() {
    let (v, d) = built(2_000, 3, encoded_len(2_000, 4));
    assert_eq!(d.width, 4);
    assert_eq!(d.count, 2_000);
    let dec = d.decode().unwrap();
    assert!(v.iter().all(|id| dec.contains(id)));
}

#[test]
fn salt_changes_the_hashes() {
    let (_, a) = built(100, 1, DIGEST_BUDGET_BYTES);
    let (_, b) = built(100, 2, DIGEST_BUDGET_BYTES);
    assert_ne!(a.hashes, b.hashes);
}

#[test]
fn wire_round_trip_is_camel_case_and_lossless() {
    let (_, d) = built(10, 42, DIGEST_BUDGET_BYTES);
    let json = serde_json::to_value(ListedIds::Digest(d.clone())).unwrap();
    assert_eq!(json["algo"], "fnv1a64-v1");
    assert_eq!(json["salt"], 42);
    let back: ListedIds = serde_json::from_value(json).unwrap();
    assert_eq!(back, ListedIds::Digest(d));
}

#[test]
fn a_malformed_value_decodes_as_invalid_not_a_parse_error() {
    let back: ListedIds = serde_json::from_value(serde_json::json!({"algo": 7})).unwrap();
    assert!(matches!(back, ListedIds::Invalid(_)), "{back:?}");
    assert!(
        matches!(back.decode(), Err(DigestError::Malformed(_))),
        "an invalid listedIds names itself, not a base64 fault"
    );
    let back: ListedIds = serde_json::from_value(serde_json::json!("nonsense")).unwrap();
    assert!(matches!(back, ListedIds::Invalid(_)));
}

#[test]
fn unknown_algo_round_trips_and_refuses_to_decode() {
    let (_, mut d) = built(10, 1, DIGEST_BUDGET_BYTES);
    d.algo = DigestAlgo::Unknown("xxh3-v9".into());
    let back: SnapshotIdDigest = serde_json::from_value(serde_json::to_value(&d).unwrap()).unwrap();
    assert_eq!(back.algo, DigestAlgo::Unknown("xxh3-v9".into()));
    assert_eq!(
        back.decode(),
        Err(DigestError::UnknownAlgo("xxh3-v9".into()))
    );
}

#[test]
fn decode_rejects_every_malformed_shape() {
    let (_, good) = built(50, 1, DIGEST_BUDGET_BYTES);

    let mut d = good.clone();
    d.width = 5;
    assert_eq!(d.decode(), Err(DigestError::BadWidth(5)));

    let mut d = good.clone();
    d.hashes = "!!!not base64".into();
    assert!(matches!(d.decode(), Err(DigestError::Base64(_))));

    let mut d = good.clone();
    d.count = 49;
    assert!(matches!(
        d.decode(),
        Err(DigestError::LengthMismatch { .. })
    ));

    let mut d = good.clone();
    let mut bytes = STANDARD.decode(&d.hashes).unwrap();
    bytes.truncate(bytes.len() - 3);
    d.hashes = STANDARD.encode(bytes);
    assert!(matches!(
        d.decode(),
        Err(DigestError::LengthMismatch { .. })
    ));

    let mut d = good;
    let mut bytes = STANDARD.decode(&d.hashes).unwrap();
    let chunks: Vec<Vec<u8>> = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .rev()
        .map(|c| c.to_vec())
        .collect();
    bytes = chunks.concat();
    d.hashes = STANDARD.encode(bytes);
    assert_eq!(d.decode(), Err(DigestError::Unsorted));
}

#[test]
fn duplicate_ids_are_counted_not_collapsed() {
    let d = SnapshotIdDigest::build(["a", "a", "b"], 9, DIGEST_BUDGET_BYTES).unwrap();
    assert_eq!(d.count, 3);
    let dec = d.decode().expect("equal neighbours are sorted");
    assert!(dec.contains("a") && dec.contains("b"));
}
