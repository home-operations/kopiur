//! The fair catalog window, membership digest and logical bytes (#476).

use super::*;

// --- issue #476: fair window, membership digest, logical bytes ----------

/// A listing entry for `user@host:/pvc/<user>` that ended `secs` after a
/// fixed epoch, with a logical size.
fn at(id: &str, user: &str, host: &str, secs: i64, size: u64) -> SnapshotListEntry {
    let t0 = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    SnapshotListEntry {
        id: id.into(),
        source: kopiur_kopia::SnapshotSource {
            user_name: user.into(),
            host: host.into(),
            path: format!("/pvc/{user}"),
        },
        description: String::new(),
        start_time: t0 + chrono::Duration::seconds(secs - 30),
        end_time: t0 + chrono::Duration::seconds(secs),
        stats: kopiur_kopia::SnapshotStats {
            total_size: size,
            ..Default::default()
        },
        root_entry: None,
        retention_reason: vec![],
        tags: Default::default(),
        incomplete: None,
    }
}

/// kopia's real `snapshot list --json` order: grouped by source (sorted),
/// ASCENDING end time within a source (`GroupBySource` + `SortByTime`).
fn kopia_order(mut v: Vec<SnapshotListEntry>) -> Vec<SnapshotListEntry> {
    v.sort_by(|a, b| {
        (
            &a.source.user_name,
            &a.source.host,
            &a.source.path,
            a.end_time,
        )
            .cmp(&(
                &b.source.user_name,
                &b.source.host,
                &b.source.path,
                b.end_time,
            ))
    });
    v
}

/// `n` snapshots of one identity, one a minute starting at `start`.
fn history(user: &str, n: usize, start: i64) -> Vec<SnapshotListEntry> {
    (0..n)
        .map(|i| {
            at(
                &format!("{user}-{i:05}"),
                user,
                "ns",
                start + 60 * i as i64,
                10,
            )
        })
        .collect()
}

#[test]
fn window_cap_defaults_and_clamps_the_test_override() {
    assert_eq!(window_cap(None), MAX_RETURNED_SNAPSHOTS);
    assert_eq!(window_cap(Some(2)), 2);
    assert_eq!(window_cap(Some(0)), 1, "a zero window is clamped to one");
}

#[test]
fn capped_window_keeps_the_newest_history_not_the_oldest() {
    // One identity, 1500 snapshots in kopia's oldest-first order: the old
    // bare truncation kept ids 0..999 — the OLDEST — and never the newest.
    let listing = kopia_order(history("app", 1500, 0));
    let prepared = prepare_catalog_entries(listing, None, 1000, 1);
    assert!(prepared.truncated);
    assert_eq!(prepared.entries.len(), 1000);
    let mut ids: Vec<&str> = prepared.entries.iter().map(|e| e.id.as_str()).collect();
    ids.sort_unstable();
    let expected: Vec<String> = (500..1500).map(|i| format!("app-{i:05}")).collect();
    assert_eq!(ids, expected.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(
        prepared.entries[0].id, "app-01499",
        "window starts at the newest"
    );
}

#[test]
fn capped_window_over_many_identities_keeps_each_ones_newest() {
    // Five identities x 300, grouped oldest-first as kopia lists them. The
    // old truncation returned identities a..c whole plus a third of d, and
    // NOTHING of e. The fair window returns each identity's newest 200.
    let mut all = Vec::new();
    for (k, user) in ["a", "b", "c", "d", "e"].into_iter().enumerate() {
        all.extend(history(user, 300, k as i64 * 7));
    }
    let prepared = prepare_catalog_entries(kopia_order(all), None, 1000, 1);
    for user in ["a", "b", "c", "d", "e"] {
        let floor = format!("{user}-00100");
        let mine: Vec<&str> = prepared
            .entries
            .iter()
            .filter(|e| e.source.user_name == user)
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(mine.len(), 200, "{user}");
        assert!(
            mine.iter().all(|id| *id >= floor.as_str()),
            "{user}: only the newest 200 (ids 100..299)"
        );
    }
}

#[test]
fn a_sparse_identity_is_never_starved_by_dense_ones() {
    // 40 dense identities x 30 recent snapshots + one sparse identity whose
    // two snapshots are far OLDER than everything else and listed last.
    let mut all = Vec::new();
    for d in 0..40 {
        all.extend(history(&format!("dense{d:02}"), 30, 1_000_000));
    }
    all.push(at("sparse-old", "zzsparse", "ns", 5, 1));
    all.push(at("sparse-new", "zzsparse", "ns", 10, 1));
    let prepared = prepare_catalog_entries(kopia_order(all), None, 1000, 1);
    assert!(prepared.truncated);
    assert!(
        prepared.entries.iter().any(|e| e.id == "sparse-new"),
        "the sparse identity's newest snapshot must be in the window"
    );
}

#[test]
fn every_identitys_window_share_is_a_newest_first_prefix_of_its_history() {
    // Uneven identities, interleaved clocks, a range of caps.
    let mut all = Vec::new();
    for (k, n) in [3usize, 17, 1, 9, 40, 2].into_iter().enumerate() {
        all.extend(history(&format!("u{k}"), n, (k as i64) * 13));
    }
    let full = kopia_order(all);
    let identities: std::collections::BTreeSet<String> =
        full.iter().map(|e| e.source.identity()).collect();
    for cap in [1usize, 5, 17, 31, 72, 500] {
        let prepared = prepare_catalog_entries(full.clone(), None, cap, 1);
        assert_eq!(prepared.entries.len(), cap.min(full.len()));
        for ident in &identities {
            let mut hist: Vec<&SnapshotListEntry> = full
                .iter()
                .filter(|e| &e.source.identity() == ident)
                .collect();
            hist.sort_by(|a, b| b.end_time.cmp(&a.end_time).then(a.id.cmp(&b.id)));
            let got: Vec<&str> = prepared
                .entries
                .iter()
                .filter(|e| &e.source.identity() == ident)
                .map(|e| e.id.as_str())
                .collect();
            let want: Vec<&str> = hist.iter().take(got.len()).map(|e| e.id.as_str()).collect();
            assert_eq!(got, want, "cap {cap}, {ident}: newest-first prefix");
        }
    }
}

#[test]
fn the_digest_covers_the_whole_post_prefilter_listing_on_every_scan() {
    let mut all = history("own", 30, 0);
    all.push(at("foreign-1", "x", "billing.west", 5, 1));
    let full = kopia_order(all);
    let own_ids: Vec<String> = (0..30).map(|i| format!("own-{i:05}")).collect();

    // Truncated: every listed id — in the window or not — is a member; the
    // prefiltered foreign id is NOT (its row must still read as absent).
    let prepared = prepare_catalog_entries(full.clone(), Some("east"), 4, 99);
    let Some(ListedIds::Digest(d)) = &prepared.listed_ids else {
        panic!("digest expected: {:?}", prepared.listed_ids)
    };
    assert_eq!(d.count, 30);
    assert_eq!(d.salt, 99, "the caller's salt is used verbatim");
    let dec = d.decode().expect("decodes");
    assert!(own_ids.iter().all(|id| dec.contains(id)));
    assert!(!dec.contains("foreign-1"));
    assert_eq!(
        prepared.listed_ids,
        SnapshotIdDigest::build(own_ids.iter().map(String::as_str), 99, DIGEST_BUDGET_BYTES)
            .map(ListedIds::Digest),
        "pure: same ids + salt give the same digest"
    );

    // NOT truncated: the digest is still written (not only when capped).
    let untruncated = prepare_catalog_entries(full, Some("east"), 1000, 7);
    assert!(!untruncated.truncated);
    assert!(matches!(untruncated.listed_ids, Some(ListedIds::Digest(ref d)) if d.count == 30));
}

#[test]
fn logical_bytes_count_sources_outside_the_window() {
    // Two sources; the cap-1 window can only show one of them, but the
    // logical bytes must be the full newest-per-source sum.
    let listing = kopia_order(vec![
        at("a1", "a", "ns", 10, 100),
        at("a2", "a", "ns", 20, 150),
        at("b1", "b", "ns", 5, 40),
    ]);
    let prepared = prepare_catalog_entries(listing, None, 1, 1);
    assert_eq!(prepared.entries.len(), 1);
    assert_eq!(prepared.logical_bytes, 150 + 40);
}

#[test]
fn logical_bytes_semantics_key_by_path_first_listed_wins_ties_and_saturate() {
    // Keyed by PATH alone (like the controller): the same path under two
    // users is one source.
    let mut other_user = at("x", "b", "ns", 30, 7);
    other_user.source.path = "/pvc/a".into();
    let v = vec![at("a1", "a", "ns", 10, 100), other_user];
    assert_eq!(logical_bytes_under_management(&v), 7);
    // Equal end_time: the first-listed entry wins.
    let v = vec![at("t1", "a", "ns", 10, 1), at("t2", "a", "ns", 10, 2)];
    assert_eq!(logical_bytes_under_management(&v), 1);
    // An out-of-range u64 saturates, and so does the sum.
    let v = vec![
        at("h1", "a", "ns", 10, u64::MAX),
        at("h2", "b", "ns", 10, u64::MAX),
    ];
    assert_eq!(logical_bytes_under_management(&v), i64::MAX);
    assert_eq!(logical_bytes_under_management(&[]), 0);
}

#[test]
fn size_trim_never_touches_the_digest_and_keeps_a_window_prefix() {
    let listing: Vec<SnapshotListEntry> = (0..6)
        .flat_map(|k| history(&format!("u{k}"), 40, k))
        .map(|mut e| {
            e.description = "d".repeat(200);
            e
        })
        .collect();
    let prepared = prepare_catalog_entries(kopia_order(listing), None, 200, 5);
    let window = prepared.entries.clone();
    let result = BootstrapResult::ready(
        false,
        Some("u".into()),
        Some(240),
        prepared.entries,
        prepared.truncated,
        0,
        None,
    )
    .with_catalog_membership(prepared.listed_ids.clone(), Some(prepared.logical_bytes));
    let before = serde_json::to_string(&result.listed_ids).unwrap();
    let guarded = enforce_result_size_budget(result, 32 * 1024);
    assert!(guarded.snapshots.len() < window.len(), "must have trimmed");
    assert!(guarded.snapshots_truncated);
    assert_eq!(
        serde_json::to_string(&guarded.listed_ids).unwrap(),
        before,
        "the digest is byte-identical after trimming"
    );
    assert_eq!(guarded.logical_bytes, Some(prepared.logical_bytes));
    assert_eq!(
        guarded.snapshots[..],
        window[..guarded.snapshots.len()],
        "survivors are a prefix of the fair window"
    );
}

/// A production-shaped listing entry: 32-hex manifest id, a cluster-suffixed
/// hostname, a canonical kopiur-meta tag plus user tags, and a ~100-byte
/// description.
fn realistic(i: usize) -> SnapshotListEntry {
    let pvc = format!("postgres-data-{:03}", i % 97);
    let mut e = at(
        &format!(
            "{:032x}",
            (i as u128).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835)
        ),
        &pvc,
        &format!("database-namespace-{:02}.east", i % 13),
        i as i64 * 60,
        1_234_567_890,
    );
    e.description = format!(
        "kopiur scheduled snapshot of pvc {pvc} by schedule nightly-{:02} (run {i:06})",
        i % 7
    );
    e.tags = BTreeMap::from([
        (
            "tag:kopiur-meta".to_string(),
            r#"{"schema":1,"src":"explicit","uid":1000,"gid":1000,"fsGroup":1000}"#.to_string(),
        ),
        ("tag:kopiur".to_string(), "config:nightly".to_string()),
        ("tag:app".to_string(), "postgres".to_string()),
    ]);
    e
}

#[test]
fn a_realistic_capped_result_with_a_large_digest_fits_the_budget() {
    // ~40k snapshots (the reporter's repository scaled up): a digest over
    // all 40k plus a full 1000-entry window must be trimmed to fit, and
    // the trim must fall on the window only.
    let listing: Vec<SnapshotListEntry> = (0..40_000).map(realistic).collect();
    let prepared = prepare_catalog_entries(
        kopia_order(listing),
        Some("east"),
        MAX_RETURNED_SNAPSHOTS,
        0x5eed,
    );
    assert_eq!(prepared.foreign_suffix_dropped, 0, "own-cluster hosts");
    assert_eq!(prepared.entries.len(), MAX_RETURNED_SNAPSHOTS);
    let Some(ListedIds::Digest(d)) = prepared.listed_ids.clone() else {
        panic!("40k ids fit the digest budget")
    };
    assert_eq!(d.count, 40_000);
    let result = BootstrapResult::ready(
        false,
        Some("u".into()),
        Some(40_000),
        prepared.entries,
        prepared.truncated,
        prepared.foreign_suffix_dropped,
        Some(12),
    )
    .with_catalog_membership(prepared.listed_ids.clone(), Some(prepared.logical_bytes));
    let guarded = enforce_result_size_budget(result, RESULT_SIZE_BUDGET_BYTES);
    let size = serde_json::to_string(&guarded).unwrap().len();
    assert!(size <= RESULT_SIZE_BUDGET_BYTES, "serialized {size} bytes");
    assert!(guarded.snapshots_truncated);
    assert!(
        guarded.snapshots.len() < MAX_RETURNED_SNAPSHOTS,
        "the digest's reservation forces the window to shorten"
    );
    assert!(!guarded.snapshots.is_empty(), "the window survives");
    assert_eq!(guarded.listed_ids, prepared.listed_ids, "digest untouched");
}

#[test]
fn a_max_size_digest_alone_leaves_most_of_the_budget_for_entries() {
    // The largest digest `build` will ever emit: the most ids the narrowest
    // width fits in DIGEST_BUDGET_BYTES.
    let n = DIGEST_BUDGET_BYTES / 4 * 3 / 4;
    let ids: Vec<String> = (0..n).map(|i| format!("{i:032x}")).collect();
    let d = SnapshotIdDigest::build(ids.iter().map(String::as_str), 1, DIGEST_BUDGET_BYTES)
        .expect("at the ceiling, still fits");
    assert_eq!(d.width, 4);
    let result = BootstrapResult::ready(
        false,
        Some("u".into()),
        Some(n as i64),
        vec![],
        true,
        0,
        Some(1),
    )
    .with_catalog_membership(Some(ListedIds::Digest(d)), Some(i64::MAX));
    let size = serde_json::to_string(&result).unwrap().len();
    assert!(
        size <= DIGEST_BUDGET_BYTES + 1024,
        "digest-only result is {size} bytes"
    );
    assert!(
        RESULT_SIZE_BUDGET_BYTES - size >= 400 * 1024,
        "at least 400 KiB stays free for the window ({size} used)"
    );
}
