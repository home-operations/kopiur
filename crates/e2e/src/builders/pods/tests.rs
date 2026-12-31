use super::*;

/// The raw-kopia pod: connect first, then only the asked-for command, over the
/// scenario's own repo PVC.
#[test]
fn repo_kopia_pod_connects_then_runs_one_command() {
    let v = serde_json::to_value(repo_kopia_pod("ns", "p", "sub", &["snapshot", "list"])).unwrap();
    assert_eq!(
        v.pointer("/spec/initContainers/0/command").unwrap(),
        &serde_json::json!([
            consts::KOPIA_BIN,
            "repository",
            "connect",
            "filesystem",
            "--path",
            consts::ISOLATED_REPO_PATH,
            "--no-auto-maintenance",
        ])
    );
    assert_eq!(
        v.pointer("/spec/containers/0/command").unwrap(),
        &serde_json::json!([
            consts::KOPIA_BIN,
            "snapshot",
            "list",
            "--no-auto-maintenance"
        ])
    );
    assert_eq!(
        v.pointer("/spec/volumes/1/persistentVolumeClaim/claimName")
            .unwrap(),
        &serde_json::json!(consts::isolated_repo_pvc("sub"))
    );
}
