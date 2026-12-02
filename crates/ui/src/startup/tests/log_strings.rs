//! The log strings an operator reads end their lines with a continuation, not an escaped backslash.

// --- the log strings an operator reads ---------------------------------

/// A multi-line log string must end its lines with a single `\` — the Rust
/// line continuation, which eats the newline and the next line's indentation.
/// `\\` is an *escaped backslash*, so the message an operator greps ends up
/// carrying a literal backslash, a newline and nine spaces in the middle of a
/// sentence.
///
/// The two forms are one character apart, look identical in a diff, and
/// differ only in output nobody sees until something has already gone wrong —
/// which is exactly when these particular messages are read. Checked across
/// the whole crate rather than this file, because the mistake is not specific
/// to it.
#[test]
fn no_log_string_ends_a_line_with_an_escaped_backslash() {
    let sources = [
        ("startup.rs", include_str!("../../startup.rs")),
        (
            "startup/tests/mod.rs",
            include_str!("../../startup/tests/mod.rs"),
        ),
        (
            "startup/tests/impersonation_targets.rs",
            include_str!("../../startup/tests/impersonation_targets.rs"),
        ),
        (
            "startup/tests/log_strings.rs",
            include_str!("../../startup/tests/log_strings.rs"),
        ),
        (
            "startup/tests/readiness.rs",
            include_str!("../../startup/tests/readiness.rs"),
        ),
        ("lib.rs", include_str!("../../lib.rs")),
        ("tests/mod.rs", include_str!("../../tests/mod.rs")),
        (
            "tests/downloads.rs",
            include_str!("../../tests/downloads.rs"),
        ),
        (
            "tests/spa_and_headers.rs",
            include_str!("../../tests/spa_and_headers.rs"),
        ),
        ("tests/timeouts.rs", include_str!("../../tests/timeouts.rs")),
        ("main.rs", include_str!("../../main.rs")),
        ("ops_listener.rs", include_str!("../../ops_listener.rs")),
        (
            "ops_listener/tests.rs",
            include_str!("../../ops_listener/tests.rs"),
        ),
        ("config.rs", include_str!("../../config.rs")),
        ("config/args.rs", include_str!("../../config/args.rs")),
        ("config/env.rs", include_str!("../../config/env.rs")),
        ("config/error.rs", include_str!("../../config/error.rs")),
        (
            "config/http_policy.rs",
            include_str!("../../config/http_policy.rs"),
        ),
        ("config/parse.rs", include_str!("../../config/parse.rs")),
        ("config/resolve.rs", include_str!("../../config/resolve.rs")),
        (
            "config/resolved.rs",
            include_str!("../../config/resolved.rs"),
        ),
        (
            "config/tests/mod.rs",
            include_str!("../../config/tests/mod.rs"),
        ),
        (
            "config/tests/auth_resolution.rs",
            include_str!("../../config/tests/auth_resolution.rs"),
        ),
        (
            "config/tests/config_errors.rs",
            include_str!("../../config/tests/config_errors.rs"),
        ),
        (
            "config/tests/limits_and_dev_hatch.rs",
            include_str!("../../config/tests/limits_and_dev_hatch.rs"),
        ),
        (
            "config/tests/value_parsers.rs",
            include_str!("../../config/tests/value_parsers.rs"),
        ),
        ("metrics.rs", include_str!("../../metrics.rs")),
        ("metrics/tests.rs", include_str!("../../metrics/tests.rs")),
        ("static_files.rs", include_str!("../../static_files.rs")),
        (
            "static_files/tests.rs",
            include_str!("../../static_files/tests.rs"),
        ),
        ("cache/stores.rs", include_str!("../../cache/stores.rs")),
        (
            "cache/stores/tests.rs",
            include_str!("../../cache/stores/tests.rs"),
        ),
        ("cache/mod.rs", include_str!("../../cache/mod.rs")),
        ("cache/tests.rs", include_str!("../../cache/tests.rs")),
        ("cache/authz.rs", include_str!("../../cache/authz.rs")),
        (
            "cache/authz/decisions.rs",
            include_str!("../../cache/authz/decisions.rs"),
        ),
        (
            "cache/authz/review.rs",
            include_str!("../../cache/authz/review.rs"),
        ),
        (
            "cache/authz/sar_key.rs",
            include_str!("../../cache/authz/sar_key.rs"),
        ),
        (
            "cache/authz/tests/mod.rs",
            include_str!("../../cache/authz/tests/mod.rs"),
        ),
        (
            "cache/authz/tests/filter_visible.rs",
            include_str!("../../cache/authz/tests/filter_visible.rs"),
        ),
        (
            "cache/authz/tests/review_flow.rs",
            include_str!("../../cache/authz/tests/review_flow.rs"),
        ),
        (
            "cache/authz/tests/sar_key.rs",
            include_str!("../../cache/authz/tests/sar_key.rs"),
        ),
        (
            "cache/authz/tests/ttl_and_bounds.rs",
            include_str!("../../cache/authz/tests/ttl_and_bounds.rs"),
        ),
        ("auth/mod.rs", include_str!("../../auth/mod.rs")),
        ("auth/tests.rs", include_str!("../../auth/tests.rs")),
        ("api/problem.rs", include_str!("../../api/problem.rs")),
        (
            "api/problem/auth.rs",
            include_str!("../../api/problem/auth.rs"),
        ),
        (
            "api/problem/tests/mod.rs",
            include_str!("../../api/problem/tests/mod.rs"),
        ),
        (
            "api/problem/tests/auth_and_csrf.rs",
            include_str!("../../api/problem/tests/auth_and_csrf.rs"),
        ),
        (
            "api/problem/tests/ops_errors.rs",
            include_str!("../../api/problem/tests/ops_errors.rs"),
        ),
        (
            "api/problem/tests/wire_response.rs",
            include_str!("../../api/problem/tests/wire_response.rs"),
        ),
    ];

    let offenders: Vec<String> = sources
        .iter()
        .flat_map(|(name, source)| {
            source
                .lines()
                .enumerate()
                .filter(|(_, line)| line.ends_with("\\\\"))
                .map(move |(n, line)| format!("{name}:{}: {}", n + 1, line.trim()))
        })
        .collect();

    assert!(
        offenders.is_empty(),
        "these lines end with an escaped backslash where they meant a line \
             continuation, so the rendered message carries a stray `\\` and a newline:\n{}",
        offenders.join("\n"),
    );
}
