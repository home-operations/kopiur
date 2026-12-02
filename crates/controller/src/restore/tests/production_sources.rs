//! [`PRODUCTION_SOURCES`] must list every production file of this module, so
//! the source-text guards that scan it cannot miss a new one.
//!
//! Mirrors `snapshot::tests::production_sources`, with two exclusions (see the
//! const's doc): test modules (a `tests/` directory or a `tests.rs` file), and
//! the pure decision layer `restore/plan.rs` + `restore/plan/**`.

use super::*;

#[test]
fn production_sources_list_every_file_of_the_module() {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut on_disk = Vec::new();
    collect(&base.join("restore"), &base, &mut on_disk);
    on_disk.sort();
    let mut listed: Vec<String> = PRODUCTION_SOURCES
        .iter()
        .map(|(f, _)| f.to_string())
        .collect();
    listed.sort();
    assert_eq!(
        listed, on_disk,
        "restore::PRODUCTION_SOURCES is out of step with src/restore/ \
         (test modules and the pure plan layer excluded)"
    );
}

/// Whether `rel` (relative to `src/`) is outside the guards' scope.
fn excluded(rel: &str) -> bool {
    rel == "restore/plan.rs" || rel.starts_with("restore/plan/") || rel.ends_with("/tests.rs")
}

fn collect(dir: &std::path::Path, base: &std::path::Path, out: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("read src/restore") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "tests") {
                continue;
            }
            collect(&path, base, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let rel = path.strip_prefix(base).expect("under src");
            let rel = rel.to_string_lossy().replace('\\', "/");
            if !excluded(&rel) {
                out.push(rel);
            }
        }
    }
}
