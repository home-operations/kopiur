use super::*;

#[test]
fn parse_rfc3339_utc_normalizes_the_offset_to_utc() {
    let t = parse_rfc3339_utc("2026-01-01T00:00:00+02:00").expect("valid RFC3339");
    assert_eq!(
        t,
        chrono::DateTime::parse_from_rfc3339("2025-12-31T22:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc)
    );
    assert_eq!(t.to_rfc3339(), "2025-12-31T22:00:00+00:00");
}

#[test]
fn malformed_timestamps_are_none() {
    for bad in ["", "garbage", "2026-01-01", "2026-13-01T00:00:00Z"] {
        assert_eq!(parse_rfc3339_utc(bad), None, "{bad:?}");
        assert_eq!(rfc3339_unix_secs(bad), None, "{bad:?}");
    }
}

#[test]
fn rfc3339_unix_secs_agrees_with_timestamp() {
    for s in [
        "2023-11-14T22:13:20Z",
        "2023-11-14T23:13:20+01:00",
        "1970-01-01T00:00:00Z",
        "2026-06-11T12:00:00.987654321-07:30",
    ] {
        let expected = chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp();
        assert_eq!(rfc3339_unix_secs(s), Some(expected), "{s}");
    }
    assert_eq!(
        rfc3339_unix_secs("2023-11-14T22:13:20Z"),
        Some(1_700_000_000)
    );
}
