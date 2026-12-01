use super::*;

/// One representative of every variant, so the read-only sweep below cannot
/// silently skip a new command.
fn all_commands() -> Vec<SessionCmd> {
    vec![
        SessionCmd::SnapshotListJson,
        SessionCmd::ShowObject {
            oid: ObjectId::parse("kdeadbeef").expect("valid oid"),
        },
    ]
}

#[test]
fn snapshot_list_renders_the_exact_argv() {
    assert_eq!(
        SessionCmd::SnapshotListJson.argv("/usr/local/bin/kopia"),
        vec![
            "/usr/local/bin/kopia",
            "snapshot",
            "list",
            "--json",
            "--all"
        ]
    );
}

#[test]
fn show_object_renders_the_exact_argv() {
    let cmd = SessionCmd::ShowObject {
        oid: ObjectId::parse("k9c0ffee").expect("valid oid"),
    };
    assert_eq!(
        cmd.argv("/usr/local/bin/kopia"),
        vec!["/usr/local/bin/kopia", "show", "k9c0ffee"]
    );
}

#[test]
fn object_id_accepts_every_shape_kopia_actually_emits() {
    // Plain content id, a *section* id (commas), a manifest entry whose id
    // carries a dash, and an indirect id — all real kopia forms. An
    // allow-list of alphanumerics would false-reject the last three and
    // break browsing on real repositories.
    // `k;rm` is accepted deliberately: a shell metacharacter is not a
    // threat here — argv is exec'd directly as a list (no shell anywhere on
    // the session path), so the leading-flag prefix is the only injection
    // vector, and an allow-list that rejected `;` would also have to guess
    // which of kopia's id shapes are legal.
    for good in ["k1a2b3", "S12,34,kabc", "kfile-a", "Ixdeadbeef", "k;rm"] {
        let oid = ObjectId::parse(good).unwrap_or_else(|e| panic!("{good:?} must parse: {e}"));
        assert_eq!(oid.as_str(), good);
    }
}

#[test]
fn object_id_rejects_anything_that_could_smuggle_a_flag() {
    // Every rejection names the value and the rule it broke.
    for (bad, needle) in [
        ("", "must not be empty"),
        ("-h", "must not start with '-'"),
        ("--config-file=/x", "must not start with '-'"),
        ("a b", "must not contain whitespace"),
        ("a\nb", "must not contain whitespace"),
        ("a/b", "must not contain '/'"),
        ("k/../x", "must not contain '/'"),
        ("k\u{7f}rm", "must be printable ASCII"),
    ] {
        let err =
            ObjectId::parse(bad).expect_err(&format!("{bad:?} must not parse as an object id"));
        assert_eq!(err.value, bad);
        let msg = err.to_string();
        assert!(msg.contains(needle), "{bad:?}: {msg}");
        assert!(msg.contains(&format!("{bad:?}")), "{bad:?}: {msg}");
    }
}

#[test]
fn no_variant_renders_a_mutating_verb() {
    // The structural guarantee, asserted: no session command's argv may
    // ever contain a kopia verb that can change the repository.
    const MUTATING: &[&str] = &[
        "delete",
        "create",
        "set",
        "policy",
        "maintenance",
        "restore",
    ];
    for cmd in all_commands() {
        let argv = cmd.argv("kopia");
        for verb in MUTATING {
            assert!(
                !argv.iter().any(|a| a == verb),
                "{cmd:?} renders mutating verb {verb}: {argv:?}"
            );
        }
    }
}
