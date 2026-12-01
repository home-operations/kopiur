use super::*;

#[test]
fn a_missing_file_is_reported_as_drift() {
    let exported = scratch("missing-export");
    let checked_in = scratch("missing-tree");
    std::fs::write(exported.join("Problem.ts"), "export type Problem = {};\n").unwrap();

    let drift = compare_trees(&exported, &checked_in).expect("compare");

    assert!(
        drift.iter().any(|d| d.contains("Problem.ts")),
        "a file present in the export and absent from the tree must be drift, got {drift:?}"
    );
}

#[test]
fn a_changed_file_is_reported_as_drift() {
    let exported = scratch("changed-export");
    let checked_in = scratch("changed-tree");
    std::fs::write(
        exported.join("Problem.ts"),
        "export type Problem = { a: string };\n",
    )
    .unwrap();
    std::fs::write(
        checked_in.join("Problem.ts"),
        "export type Problem = { b: string };\n",
    )
    .unwrap();

    let drift = compare_trees(&exported, &checked_in).expect("compare");

    assert!(
        drift.iter().any(|d| d.contains("Problem.ts")),
        "differing bytes must be drift, got {drift:?}"
    );
}

#[test]
fn identical_trees_are_not_drift() {
    let exported = scratch("identical-export");
    let checked_in = scratch("identical-tree");
    std::fs::write(exported.join("Problem.ts"), "export type Problem = {};\n").unwrap();
    std::fs::write(checked_in.join("Problem.ts"), "export type Problem = {};\n").unwrap();

    let drift = compare_trees(&exported, &checked_in).expect("compare");

    assert!(
        drift.is_empty(),
        "identical trees are not drift, got {drift:?}"
    );
}

/// A type deleted in Rust must take its `.ts` with it, or the SPA keeps
/// importing a shape the server no longer serializes.
#[test]
fn a_stale_file_is_reported_as_drift() {
    let exported = scratch("stale-export");
    let checked_in = scratch("stale-tree");
    std::fs::write(checked_in.join("Removed.ts"), "export type Removed = {};\n").unwrap();

    let drift = compare_trees(&exported, &checked_in).expect("compare");

    assert!(
        drift.iter().any(|d| d.contains("Removed.ts")),
        "a file the export no longer produces must be drift, got {drift:?}"
    );
}

/// Only `*.ts` participates, so a sibling `README.md` or a subdirectory is
/// neither drift nor a sweep target.
#[test]
fn non_typescript_files_are_ignored() {
    let exported = scratch("ignore-export");
    let checked_in = scratch("ignore-tree");
    std::fs::write(checked_in.join("README.md"), "# generated\n").unwrap();
    std::fs::create_dir_all(checked_in.join("nested")).unwrap();

    let drift = compare_trees(&exported, &checked_in).expect("compare");

    assert!(
        drift.is_empty(),
        "only .ts files are compared, got {drift:?}"
    );
}

/// A nested export escapes the flat gate entirely, so it must be an error
/// rather than something the comparison quietly ignores.
#[test]
fn a_nested_export_is_rejected() {
    let flat = scratch("nested-flat");
    std::fs::write(flat.join("Problem.ts"), "export type Problem = {};\n").unwrap();
    reject_nested_output(&flat).expect("a flat export is fine");

    let nested = scratch("nested-bad");
    std::fs::create_dir_all(nested.join("sub")).unwrap();
    std::fs::write(
        nested.join("sub").join("Deep.ts"),
        "export type Deep = {};\n",
    )
    .unwrap();

    let err = reject_nested_output(&nested).expect_err("a nested export must be rejected");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("sub") && msg.contains("flat"),
        "the error must name the offending directory and say why it is a problem, got: {msg}"
    );
}

/// The barrel is a sibling of the generated directory, not a file inside it,
/// so no `gen-ui-types` run can sweep it. Asserted on the constants rather
/// than on behaviour because the sweep never *sees* the barrel — which is
/// exactly the property worth pinning.
#[test]
fn the_barrel_lives_outside_the_swept_directory() {
    let barrel = Path::new(UI_TYPES_BARREL);
    assert!(
        !barrel.starts_with(UI_TYPES_DIR),
        "{UI_TYPES_BARREL} must not sit inside {UI_TYPES_DIR}: the stale-file \
             sweep owns that directory and would delete the barrel"
    );
    assert_eq!(
        barrel.parent(),
        Path::new(UI_TYPES_DIR).parent(),
        "the barrel must be a sibling of the generated directory"
    );
    assert!(
        workspace_root().join(UI_TYPES_BARREL).is_file(),
        "the SPA's re-export barrel is missing; the generated types are \
             unusable without it"
    );
}

/// The barrel is hand-maintained, so nothing stops a new wire type from
/// being exported to `.ts` and never re-exported. This is what stops it.
#[test]
fn the_barrel_reexports_every_generated_type() {
    let generated: BTreeSet<String> = list_ts(&workspace_root().join(UI_TYPES_DIR))
        .expect("list generated types")
        .iter()
        .map(|n| n.trim_end_matches(".ts").to_owned())
        .collect();
    let barrel =
        std::fs::read_to_string(workspace_root().join(UI_TYPES_BARREL)).expect("read the barrel");

    // Every `export` line must parse. Silently dropping one the parser did
    // not recognise would report it as "missing from the barrel", pointing
    // the reader at the wrong file; this names the real problem instead.
    let (parsed, unparsed): (Vec<_>, Vec<_>) = barrel
        .lines()
        .filter(|l| l.trim_start().starts_with("export"))
        .map(|l| (l, parse_barrel_line(l)))
        .partition(|(_, name)| name.is_some());
    assert!(
        unparsed.is_empty(),
        "{UI_TYPES_BARREL} has export line(s) this test cannot parse; it expects \
             `export type {{ Name }} from \"./types/Name\";`. Offending line(s): {:?}",
        unparsed.iter().map(|(l, _)| l).collect::<Vec<_>>()
    );
    let exported: BTreeSet<String> = parsed.into_iter().filter_map(|(_, name)| name).collect();

    assert!(!generated.is_empty(), "no generated types were found");
    assert_eq!(
        generated,
        exported,
        "{UI_TYPES_BARREL} is out of step with {UI_TYPES_DIR}. Missing from \
             the barrel: {:?}; re-exported but not generated: {:?}",
        generated.difference(&exported).collect::<Vec<_>>(),
        exported.difference(&generated).collect::<Vec<_>>(),
    );
}

#[test]
fn normalize_strips_trailing_whitespace_and_pins_a_final_newline() {
    assert_eq!(normalize("a   \nb\t\t\n"), "a\nb\n");
    assert_eq!(normalize("no trailing newline"), "no trailing newline\n");
    assert_eq!(normalize("  keeps: indent;   \n"), "  keeps: indent;\n");
    assert_eq!(normalize(""), "");
}

/// The real export must survive normalization: no line may keep trailing
/// whitespace (`.editorconfig` would trim it and the byte-exact gate would
/// go red), and re-exporting must produce the identical bytes.
#[test]
fn the_real_export_is_normalized_and_idempotent() {
    let first = scratch("real-first");
    let second = scratch("real-second");
    export_to(&first).expect("export");
    export_to(&second).expect("re-export");

    let files = list_ts(&first).expect("list");
    assert!(
        files.len() > 50,
        "expected the whole wire contract, got {} files",
        files.len()
    );

    for name in &files {
        let body = std::fs::read_to_string(first.join(name)).unwrap();
        for (i, line) in body.lines().enumerate() {
            assert_eq!(
                line.trim_end_matches([' ', '\t']),
                line,
                "{name}:{} keeps trailing whitespace after normalization",
                i + 1
            );
        }
        assert!(
            body.ends_with('\n'),
            "{name} must end with exactly one newline"
        );
    }

    let drift = compare_trees(&first, &second).expect("compare");
    assert!(
        drift.is_empty(),
        "the export must be deterministic, got {drift:?}"
    );
}

/// `run(false)` must remove a `.ts` the export no longer produces, and
/// `run(true)` must then be clean — the write/check round trip the CI gate
/// depends on.
#[test]
fn sync_writes_the_export_and_sweeps_stale_files() {
    let exported = scratch("sync-export");
    let target = scratch("sync-target");
    std::fs::write(exported.join("Kept.ts"), "export type Kept = {};\n").unwrap();
    std::fs::write(target.join("Gone.ts"), "export type Gone = {};\n").unwrap();
    std::fs::write(target.join("keep-me.txt"), "not typescript\n").unwrap();

    let (written, deleted) = sync_tree(&exported, &target).expect("sync");

    assert_eq!((written, deleted), (1, 1), "one written, one swept");
    assert!(
        target.join("Kept.ts").is_file(),
        "the export must be written"
    );
    assert!(
        !target.join("Gone.ts").exists(),
        "a stale type must be swept"
    );
    assert!(
        target.join("keep-me.txt").is_file(),
        "the sweep must not reach non-TypeScript files"
    );
    assert!(
        compare_trees(&exported, &target)
            .expect("compare")
            .is_empty(),
        "a synced tree must not drift"
    );
}

/// Pull the re-exported type name out of one barrel line, tolerating any
/// spacing: `export type { Name } from "./types/Name";` → `Name`.
fn parse_barrel_line(line: &str) -> Option<String> {
    let (name, _) = line
        .trim()
        .strip_prefix("export type")?
        .trim_start()
        .strip_prefix('{')?
        .split_once('}')?;
    let name = name.trim();
    (!name.is_empty() && !name.contains(',')).then(|| name.to_owned())
}

/// A scratch directory for one test case, removed when the test ends.
///
/// The production [`Scratch`] deliberately, not a fixed `/tmp` path: two
/// worktrees on one box run this suite concurrently, and a shared name means
/// each run's `remove_dir_all` deletes the other's fixtures mid-test. A
/// `/tmp` path can also already be owned by another user, failing the test
/// with a permission error that has nothing to do with the code.
fn scratch(name: &str) -> Scratch {
    Scratch::new(&format!("test-{name}")).expect("create a test scratch directory")
}
