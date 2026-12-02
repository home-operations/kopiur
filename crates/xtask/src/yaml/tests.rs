//! Unit tests for the shared checked-in YAML loader.

use serde::Deserialize;

use super::*;

#[derive(Debug, Deserialize)]
struct Shape {
    #[allow(dead_code)]
    allow: Vec<String>,
}

#[test]
fn load_checked_in_names_path_on_parse_error() {
    let dir = std::env::temp_dir().join(format!("xtask-yaml-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("bad-allowlist.yaml");
    std::fs::write(&p, "allow: [unterminated\n").unwrap();
    let err = load_file::<Shape>(&p).unwrap_err();
    let chain = format!("{err:#}");
    assert!(
        chain.contains(&format!("parsing {}", p.display())),
        "error must name the file: {chain}"
    );
    let missing = dir.join("absent.yaml");
    let err = load_file::<Shape>(&missing).unwrap_err();
    assert!(format!("{err:#}").contains(&format!("reading {}", missing.display())));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn load_checked_in_reads_a_real_allowlist() {
    let a: crate::phases::Allowlist = load_checked_in("crates/xtask/phase-allowlist.yaml").unwrap();
    assert!(!a.allow.is_empty());
}
