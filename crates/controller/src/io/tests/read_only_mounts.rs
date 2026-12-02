// --- repository volumes are built only by the access-typed helper ---

/// Every `.rs` file under the controller and the shared ops crate, with its
/// text. Sanity-floored so a moved tree can't make the guards vacuous.
fn scanned_sources() -> Vec<(std::path::PathBuf, String)> {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read src dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    walk(&crates.join("controller/src"), &mut files);
    walk(&crates.join("ops/src"), &mut files);
    assert!(
        files.len() > 50,
        "sanity: expected to scan the controller + ops sources, found {} files",
        files.len()
    );
    files
        .into_iter()
        .map(|f| {
            let text = std::fs::read_to_string(&f).expect("read source");
            (f, text)
        })
        .collect()
}

/// Every call of `name(` in the scanned sources (comment lines skipped), as
/// `(file:line, argument text, text right after the closing paren)`. The
/// arguments are joined across lines up to the BALANCED closing paren, so a
/// multi-line call is seen whole.
fn calls_of(name: &str) -> Vec<(String, String, String)> {
    // This file is scanned too (it lives under controller/src) and is NOT
    // excluded. Its doc comments are skipped as comment lines, and the call
    // sites pass bare names (`"filesystem_repo_volume"`, no `(`). The one
    // self-match is the assert message spelling `filesystem_repo_volume(backend,
    // access)`: harmless, because its arguments hold no literal `ReadOnly` and
    // the `>= 10` sanity floor does not depend on it.
    let needle = format!("{name}(");
    let mut found = Vec::new();
    for (file, text) in scanned_sources() {
        let mut line_starts = vec![0];
        line_starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        let mut from = 0;
        while let Some(rel) = text[from..].find(&needle) {
            let at = from + rel;
            from = at + needle.len();
            let line_no = line_starts.partition_point(|&s| s <= at);
            let line_start = line_starts[line_no - 1];
            if text[line_start..at].trim_start().starts_with("//") {
                continue;
            }
            let (mut depth, mut end) = (1usize, from);
            for (i, c) in text[from..].char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    end = from + i;
                    break;
                }
            }
            let args = text[from..end]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let after: String = text[end + 1..].chars().take(16).collect();
            found.push((format!("{}:{line_no}", file.display()), args, after));
        }
    }
    found
}

/// Calls of `filesystem_repo_mount_source(..)` that are NOT exactly a
/// `filesystem_repo_mount_source(..).is_none()` probe: each would be a
/// hand-built repository `VolumeMountSpec` bypassing `filesystem_repo_volume`.
fn hand_built_repository_mounts() -> Vec<String> {
    calls_of("filesystem_repo_mount_source")
        .into_iter()
        .filter(|(_, _, after)| !after.starts_with(".is_none()"))
        .map(|(site, args, after)| format!("{site}: ({args}){after}"))
        .collect()
}

/// `filesystem_repo_volume(..)` calls passing a LITERAL read-only access. The
/// access must be the one the mover CONNECTS with (an op's access constant or
/// `operation.repository_access()`); a literal `ReadOnly` re-opens the
/// read-only-mount-under-read-write-connect bug class through the helper.
fn literal_read_only_volume_calls() -> Vec<String> {
    let literal = "RepositoryAccess::ReadOnly";
    calls_of("filesystem_repo_volume")
        .into_iter()
        .filter(|(_, args, _)| args.contains(literal))
        .map(|(site, args, _)| format!("{site}: ({args})"))
        .collect()
}

/// The populator-fanout flake's bug class, made a guard. The restore mover
/// mounted a filesystem repository with a literal `read_only: true` while the
/// mover connected kopia read-write — two decisions in two crates that nothing
/// tied together — and every restore over a repository at kopia's manifest
/// auto-compaction threshold failed `read-only file system`.
///
/// A repository volume is now built ONLY by
/// `kopiur_mover::repo_meta::filesystem_repo_volume(backend, access)`, which
/// derives `readOnly` from the `RepositoryAccess` the mover connects with (the
/// type enforces what this test once checked textually; the helper is pinned
/// by `repo_meta::tests::filesystem_repo_volume_read_only_follows_access`).
/// This guard keeps it the only way: a site that calls
/// `filesystem_repo_mount_source` directly (anything but a
/// `filesystem_repo_mount_source(..).is_none()` probe) is hand-building a mount
/// whose `read_only` nothing ties to the connect, and fails here.
#[test]
fn repository_volumes_are_built_only_by_the_access_typed_helper() {
    let sites = hand_built_repository_mounts();
    assert!(
        sites.is_empty(),
        "repository volume(s) built by hand from `filesystem_repo_mount_source`: {sites:#?}. \
         A read-only mount under a read-write kopia connect fails every read once kopia \
         auto-compacts the repository's manifests (the populator-fanout flake). Build the \
         mount with `filesystem_repo_volume(backend, access)` instead, passing \
         `RepositoryAccess::ReadWrite` for a site that writes, or the op's access \
         (`operation.repository_access()`, `SnapshotReplicateOp::SOURCE_ACCESS`, \
         `SeedOpSpec::SOURCE_ACCESS`, `BrowseSessionOp::REPOSITORY_ACCESS`)."
    );
}

/// The helper takes an access, so a read-only mount can still be spelled as a
/// literal `RepositoryAccess::ReadOnly` argument — decoupled from what the
/// mover actually connects with. No controller/ops site legitimately does
/// that today (read-only sites pass their op's access constant or
/// `operation.repository_access()`), so any literal fails here.
#[test]
fn repository_volumes_never_pass_a_literal_read_only_access() {
    let all = calls_of("filesystem_repo_volume").len();
    assert!(
        all >= 10,
        "sanity: expected the controller's repository volume sites, found {all}"
    );
    let sites = literal_read_only_volume_calls();
    assert!(
        sites.is_empty(),
        "repository volume(s) built with a literal read-only access: {sites:#?}. A read-only \
         mount is only safe under a read-only kopia connect, so pass the access the mover \
         connects with — `operation.repository_access()` or the op's access constant \
         (`SnapshotReplicateOp::SOURCE_ACCESS`, `SeedOpSpec::SOURCE_ACCESS`, \
         `BrowseSessionOp::REPOSITORY_ACCESS`) — or `RepositoryAccess::ReadWrite` for a site \
         that writes."
    );
}
