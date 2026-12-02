use super::*;
use chrono::TimeZone;

#[test]
fn table_pads_columns_and_strips_trailing_space() {
    let mut t = Table::new(vec!["NAME", "PHASE"]);
    t.push(vec!["a-very-long-name".into(), "Running".into()]);
    t.push(vec!["b".into(), "Succeeded".into()]);
    let rendered = t.render();
    let lines: Vec<&str> = rendered.lines().collect();
    assert_eq!(lines[0], "NAME              PHASE");
    assert_eq!(lines[1], "a-very-long-name  Running");
    assert_eq!(lines[2], "b                 Succeeded");
    assert!(lines.iter().all(|l| !l.ends_with(' ')));
}

#[test]
fn human_age_matches_kubectl_style() {
    let now = Utc.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap();
    let at = |secs: i64| now - chrono::Duration::seconds(secs);
    assert_eq!(human_age(at(42), now), "42s");
    assert_eq!(human_age(at(119), now), "119s");
    assert_eq!(human_age(at(120), now), "2m");
    assert_eq!(human_age(at(3 * 3600), now), "3h");
    assert_eq!(human_age(at(40 * 3600), now), "40h");
    assert_eq!(human_age(at(3 * 86400), now), "3d");
    assert_eq!(human_age(at(800 * 86400), now), "2y");
    // A clock-skewed future timestamp clamps to 0s rather than going negative.
    assert_eq!(human_age(now + chrono::Duration::seconds(30), now), "0s");
}

/// An externally-tagged enum like the CRDs' `backend: { s3: {...} }` unions.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum Backend {
    S3 { bucket: String },
}

#[derive(serde::Serialize)]
struct Holder {
    backend: Backend,
}

#[test]
fn structured_yaml_uses_cluster_encoding_for_externally_tagged_enum() {
    let holder = Holder {
        backend: Backend::S3 { bucket: "b".into() },
    };
    let got = structured(&holder, Structured::Yaml, "test").unwrap();
    let via_value = to_yaml(&serde_json::to_value(&holder).unwrap()).unwrap();
    assert_eq!(got, via_value);
    // The plain-mapping encoding, never a YAML `!tag`.
    assert!(got.contains("s3:"), "{got}");
    assert!(!got.contains('!'), "{got}");
}

#[test]
fn structured_json_ends_with_newline() {
    let got = structured(&serde_json::json!({"a": 1}), Structured::Json, "test").unwrap();
    assert_eq!(got, "{\n  \"a\": 1\n}\n");
}

#[test]
fn not_a_resource_names_the_report() {
    let msg = not_a_resource("status report as -o name (use -o json)").to_string();
    assert!(msg.contains("status report as -o name"), "{msg}");
}
