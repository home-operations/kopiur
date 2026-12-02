// --- repository volumes are built only by the access-typed helper ---

/// Every call of `filesystem_repo_mount_source(..)` across the controller and
/// the shared ops crate that is NOT a bare `.is_none()` probe, as
/// `file:line: source`. Each such call would be a hand-built repository
/// `VolumeMountSpec` bypassing `filesystem_repo_volume`.
fn hand_built_repository_mounts() -> Vec<String> {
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
    // Assembled at runtime so this test's own source never matches.
    let call = format!("{}(", "filesystem_repo_mount_source");
    let mut found = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).expect("read source");
        for (i, line) in text.lines().enumerate() {
            let trimmed = line.trim_start();
            if !line.contains(&call) || trimmed.starts_with("//") || line.contains(".is_none()") {
                continue;
            }
            found.push(format!("{}:{}: {}", file.display(), i + 1, line.trim()));
        }
    }
    found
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
/// `filesystem_repo_mount_source` directly (anything but an `.is_none()`
/// probe) is hand-building a mount whose `read_only` nothing ties to the
/// connect, and fails here.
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
