use super::*;

#[tokio::test]
async fn offline_mode_2a_repository_points_policy_at_existing_repo_with_no_secrets() {
    let dir = scratch("2a");
    let src = write(&dir, "src.yaml", KOPIA_SOURCE);
    let (global, args) = parse(&[
        "kubectl-kopiur",
        "migrate",
        "volsync",
        "-f",
        &src,
        "--repository",
        "nas",
    ]);
    let out = run(&global, &args).await.unwrap();
    // No Repository object emitted (its tell is passwordSecretRef); the
    // policy points at the named repo.
    assert!(!out.text.contains("passwordSecretRef"), "{}", out.text);
    assert!(out.text.contains("kind: SnapshotPolicy"), "{}", out.text);
    assert!(out.text.contains("name: nas"), "{}", out.text);
}

#[tokio::test]
async fn offline_mode_2b_restic_resolves_secret_files_with_placeholder_password() {
    let dir = scratch("2b-restic");
    let src = write(&dir, "src.yaml", RESTIC_SOURCE);
    let sec = write(&dir, "sec.yaml", RESTIC_SECRET);
    let out_dir = dir.join("out");
    let (global, args) = parse(&[
        "kubectl-kopiur",
        "migrate",
        "volsync",
        "-f",
        &src,
        "--resolve-secrets",
        "--secrets",
        &sec,
        "--out-dir",
        out_dir.to_str().unwrap(),
    ]);
    let out = run(&global, &args).await.unwrap();
    assert!(out.text.contains("wrote"), "{}", out.text);
    // _shared.yaml carries the Repository + creds + password placeholder.
    let shared = std::fs::read_to_string(out_dir.join("_shared.yaml")).unwrap();
    assert!(shared.contains("kind: Repository"), "{shared}");
    assert!(shared.contains("REPLACE_ME"), "{shared}");
    assert!(shared.contains("AWS_ACCESS_KEY_ID"), "{shared}");
    // app.yaml carries the policy/schedule, not the Repository (whose tell
    // is passwordSecretRef).
    let app = std::fs::read_to_string(out_dir.join("app.yaml")).unwrap();
    assert!(app.contains("kind: SnapshotPolicy"), "{app}");
    assert!(!app.contains("passwordSecretRef"), "{app}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn offline_mode_2b_kopia_adopts_in_place_no_placeholder() {
    let dir = scratch("2b-kopia");
    let src = write(&dir, "src.yaml", KOPIA_SOURCE);
    let sec = write(&dir, "sec.yaml", KOPIA_SECRET);
    let (global, args) = parse(&[
        "kubectl-kopiur",
        "migrate",
        "volsync",
        "-f",
        &src,
        "--resolve-secrets",
        "--secrets",
        &sec,
    ]);
    let out = run(&global, &args).await.unwrap();
    // Adopted in place: password referenced, never copied; no placeholder.
    assert!(out.text.contains("kind: Repository"), "{}", out.text);
    assert!(!out.text.contains("REPLACE_ME"), "{}", out.text);
    assert!(!out.text.contains("the-real-password"), "{}", out.text);
    assert!(out.text.contains("passwordSecretRef"), "{}", out.text);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn offline_shared_repository_is_deduped_across_two_sources() {
    let dir = scratch("dedup");
    // Two sources sharing one Secret.
    let two = "\
apiVersion: volsync.backube/v1alpha1
kind: ReplicationSource
metadata: { name: app-a, namespace: media }
spec:
  sourcePVC: a-data
  kopia: { repository: vs-kopia }
---
apiVersion: volsync.backube/v1alpha1
kind: ReplicationSource
metadata: { name: app-b, namespace: media }
spec:
  sourcePVC: b-data
  kopia: { repository: vs-kopia }
";
    let src = write(&dir, "src.yaml", two);
    let sec = write(&dir, "sec.yaml", KOPIA_SECRET);
    let out_dir = dir.join("out");
    let (global, args) = parse(&[
        "kubectl-kopiur",
        "migrate",
        "volsync",
        "-f",
        &src,
        "--resolve-secrets",
        "--secrets",
        &sec,
        "--out-dir",
        out_dir.to_str().unwrap(),
    ]);
    run(&global, &args).await.unwrap();
    // Exactly one Repository, in _shared.yaml; one file per source.
    let shared = std::fs::read_to_string(out_dir.join("_shared.yaml")).unwrap();
    assert_eq!(shared.matches("kind: Repository").count(), 1, "{shared}");
    assert!(out_dir.join("app-a.yaml").exists());
    assert!(out_dir.join("app-b.yaml").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn empty_repository_field_names_the_offending_source() {
    let dir = scratch("emptyname");
    let bad = "\
apiVersion: volsync.backube/v1alpha1
kind: ReplicationSource
metadata: { name: app, namespace: media }
spec:
  sourcePVC: app-data
  kopia: {}
";
    let src = write(&dir, "src.yaml", bad);
    let sec = write(&dir, "sec.yaml", KOPIA_SECRET);
    let (global, args) = parse(&[
        "kubectl-kopiur",
        "migrate",
        "volsync",
        "-f",
        &src,
        "--resolve-secrets",
        "--secrets",
        &sec,
    ]);
    let err = run(&global, &args).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("media/app"), "{msg}");
    assert!(msg.contains("spec.kopia.repository"), "{msg}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn validate_args_rejects_invalid_offline_combinations() {
    // R1: --apply with offline input.
    let (g, a) = parse(&[
        "kubectl-kopiur",
        "migrate",
        "volsync",
        "-f",
        "x.yaml",
        "--repository",
        "r",
        "--apply",
    ]);
    assert!(
        validate_args(&g, &a)
            .unwrap_err()
            .to_string()
            .contains("--apply")
    );

    // R3: offline --resolve-secrets with no Secret source.
    let (g, a) = parse(&[
        "kubectl-kopiur",
        "migrate",
        "volsync",
        "-f",
        "x.yaml",
        "--resolve-secrets",
    ]);
    assert!(
        validate_args(&g, &a)
            .unwrap_err()
            .to_string()
            .contains("no Secret source")
    );

    // R4: secret flags without offline input.
    let (g, a) = parse(&[
        "kubectl-kopiur",
        "migrate",
        "volsync",
        "--resolve-secrets",
        "--secrets",
        "s.yaml",
    ]);
    assert!(
        validate_args(&g, &a)
            .unwrap_err()
            .to_string()
            .contains("only apply to offline input")
    );

    // A clean offline combo validates.
    let (g, a) = parse(&[
        "kubectl-kopiur",
        "migrate",
        "volsync",
        "-f",
        "x.yaml",
        "--repository",
        "r",
    ]);
    assert!(validate_args(&g, &a).is_ok());
}
