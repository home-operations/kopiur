//! Operation-level variants (directory listing, mover image, session
//! namespace): each says what failed and carries the fix.

use super::*;

#[test]
fn not_a_directory_points_at_cat_download() {
    let msg = OpsError::NotADirectory {
        path: "a.txt".into(),
        entry_type: "f".into(),
    }
    .to_string();
    assert!(msg.contains("is not a directory"), "{msg}");
    assert!(msg.contains("cat`/`download"), "{msg}");
}

#[test]
fn mover_image_resolution_failures_carry_the_fix() {
    let msg = OpsError::MoverImageUnresolvable {
        why: "2 Deployments match".into(),
        fix: "remove the impostor".into(),
    }
    .to_string();
    assert!(msg.contains("cannot resolve the mover image"), "{msg}");
    assert!(msg.contains("remove the impostor"), "{msg}");
}

#[test]
fn cross_namespace_repo_session_names_the_gc_hazard_and_local_escape() {
    let msg = OpsError::RepoOutsideSessionNamespace {
        repo: "Repository/nas".into(),
        repo_namespace: "backups".into(),
        session_namespace: "media".into(),
    }
    .to_string();
    assert!(msg.contains("cross-namespace owners"), "{msg}");
    assert!(msg.contains("--local"), "{msg}");
}
