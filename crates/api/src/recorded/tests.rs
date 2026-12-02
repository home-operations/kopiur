use super::*;

fn meta(
    src: RecordedSrc,
    uid: Option<i64>,
    gid: Option<i64>,
    fs: Option<i64>,
) -> RecordedSnapshotMeta {
    RecordedSnapshotMeta {
        schema: KOPIUR_META_SCHEMA_V1,
        src,
        uid,
        gid,
        fs_group: fs,
    }
}

fn tags_with(key: &str, value: &str) -> BTreeMap<String, String> {
    BTreeMap::from([(key.to_string(), value.to_string())])
}

#[test]
fn encode_is_compact_single_line_camel_case() {
    let m = meta(RecordedSrc::Inherited, Some(1000), Some(1000), Some(65532));
    let s = encode_meta_tag(&m);
    assert!(!s.contains('\n'), "single line: {s}");
    assert!(!s.contains(' '), "compact: {s}");
    assert_eq!(
        s,
        r#"{"schema":1,"src":"inherited","uid":1000,"gid":1000,"fsGroup":65532}"#
    );
}

#[test]
fn encode_elides_absent_optionals() {
    let m = meta(RecordedSrc::Defaults, None, None, None);
    assert_eq!(encode_meta_tag(&m), r#"{"schema":1,"src":"defaults"}"#);
}

#[test]
fn round_trips_through_both_key_shapes() {
    let m = meta(RecordedSrc::Explicit, Some(3001), None, Some(3001));
    let value = encode_meta_tag(&m);
    // The raw manifest key shape (`tag:` prefix, kopia 0.23.1-verified).
    let prefixed = tags_with("tag:kopiur-meta", &value);
    assert_eq!(
        decode_meta_tag(&prefixed),
        MetaTagDecode::Decoded(m.clone())
    );
    // The bare key shape (prefix-stripped / mover-normalized wire).
    let bare = tags_with("kopiur-meta", &value);
    assert_eq!(decode_meta_tag(&bare), MetaTagDecode::Decoded(m));
}

#[test]
fn absent_tag_decodes_absent() {
    assert_eq!(decode_meta_tag(&BTreeMap::new()), MetaTagDecode::Absent);
    // Other tags present, ours absent.
    let other = tags_with("tag:kopiur", "config:nightly");
    assert_eq!(decode_meta_tag(&other), MetaTagDecode::Absent);
}

#[test]
fn minimal_v1_value_decodes() {
    let t = tags_with("kopiur-meta", r#"{"schema":1,"src":"inherited"}"#);
    assert_eq!(
        decode_meta_tag(&t),
        MetaTagDecode::Decoded(meta(RecordedSrc::Inherited, None, None, None))
    );
}

#[test]
fn unknown_extra_fields_are_accepted_forward_compat() {
    let t = tags_with(
        "kopiur-meta",
        r#"{"schema":1,"src":"explicit","uid":0,"futureField":{"x":1}}"#,
    );
    assert_eq!(
        decode_meta_tag(&t),
        MetaTagDecode::Decoded(meta(RecordedSrc::Explicit, Some(0), None, None))
    );
}

#[test]
fn unknown_src_string_decodes_to_unknown_not_malformed() {
    let t = tags_with("kopiur-meta", r#"{"schema":1,"src":"workload","uid":7}"#);
    assert_eq!(
        decode_meta_tag(&t),
        MetaTagDecode::Decoded(meta(RecordedSrc::Unknown, Some(7), None, None))
    );
}

#[test]
fn newer_schema_degrades_to_unsupported() {
    let t = tags_with(
        "tag:kopiur-meta",
        r#"{"schema":2,"src":"inherited","uid":0}"#,
    );
    assert_eq!(
        decode_meta_tag(&t),
        MetaTagDecode::UnsupportedSchema { schema: 2 }
    );
}

#[test]
fn malformed_values_degrade_with_a_reason_never_an_error() {
    for (value, why) in [
        ("not json at all", "bad JSON"),
        ("{}", "missing schema"),
        (
            r#"{"schema":"one","src":"inherited"}"#,
            "non-integer schema",
        ),
        (r#"{"schema":1}"#, "missing src"),
        (
            r#"{"schema":1,"src":"inherited","uid":"root"}"#,
            "bad uid type",
        ),
    ] {
        let t = tags_with("kopiur-meta", value);
        match decode_meta_tag(&t) {
            MetaTagDecode::Malformed { reason } => {
                assert!(!reason.is_empty(), "{why}: reason must be actionable");
            }
            other => panic!("{why}: expected Malformed, got {other:?}"),
        }
    }
}

#[test]
fn src_serializes_lowercase_and_unknown_round_trips_as_a_string() {
    assert_eq!(
        serde_json::to_value(RecordedSrc::Inherited).unwrap(),
        "inherited"
    );
    assert_eq!(
        serde_json::to_value(RecordedSrc::Explicit).unwrap(),
        "explicit"
    );
    assert_eq!(
        serde_json::to_value(RecordedSrc::Defaults).unwrap(),
        "defaults"
    );
    // A decoded-Unknown stored on status must survive the CRD schema, so it
    // serializes as its own canonical string.
    assert_eq!(
        serde_json::to_value(RecordedSrc::Unknown).unwrap(),
        "unknown"
    );
    let back: RecordedSrc = serde_json::from_value(serde_json::json!("unknown")).unwrap();
    assert_eq!(back, RecordedSrc::Unknown);
}

#[test]
fn truncate_utf8_is_char_boundary_safe() {
    assert_eq!(truncate_utf8("hello", 10), "hello");
    assert_eq!(truncate_utf8("hello", 3), "hel");
    // 'é' is 2 bytes; cutting mid-char backs off to the boundary.
    let s = "aé"; // bytes: a=1, é=2 → len 3
    assert_eq!(truncate_utf8(s, 2), "a");
    assert_eq!(truncate_utf8(s, 3), "aé");
    assert_eq!(truncate_utf8("日本語", 4), "日"); // 3-byte chars
    assert_eq!(truncate_utf8("", 0), "");
}

#[test]
fn truncate_utf8_backs_off_a_mid_codepoint_cut_for_every_width() {
    // 4-byte char: every cut inside it backs off to the char's start.
    let s = "ab🦀cd"; // a=0, b=1, 🦀=2..6, c=6
    for cut in 3..=5 {
        assert_eq!(truncate_utf8(s, cut), "ab", "cut at {cut} splits 🦀");
    }
    assert_eq!(truncate_utf8(s, 6), "ab🦀");
    // A cut inside the very first char yields the empty string, never a panic.
    assert_eq!(truncate_utf8("🦀", 3), "");
}
